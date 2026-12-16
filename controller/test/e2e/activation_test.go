//go:build e2e

package e2e_test

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"testing"
	"time"

	"istio.io/istio/pkg/test/util/assert"
	"istio.io/istio/pkg/test/util/retry"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"

	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils/portforward"
	"github.com/agentgateway/agentgateway/controller/test/e2e/base"
	"github.com/agentgateway/agentgateway/controller/test/testutils"
)

const (
	activationBackend = "activation-backend"
	// The proxy stats port, which serves /metrics.
	gatewayStatsPort = 15020
)

func TestBackendActivation(tt *testing.T) {
	t := New(tt)
	t.Apply(manifest("activation", "activation.yaml"))
	t.Send("activation.example.com/", base.ExpectOK())
	metrics := gatewayMetricsURL(t)

	scaleActivationBackend(t, 0)

	// With no replicas the route's 2s maxWait expires. Retry until pod termination and
	// EndpointSlice removal reach the gateway, which the max_wait outcome proves, rather than
	// failing on a stale endpoint. Compare against a baseline taken before each request so an
	// earlier max_wait sample cannot satisfy the check, and time the request so a fast 503 cannot
	// pass for an expired hold. The 6s client timeout fails a hold that ignores the 2s maxWait.
	retry.UntilSuccessOrFail(t, func() error {
		before, err := scrapeActivationMetrics(t.Ctx, metrics)
		if err != nil {
			return err
		}
		start := time.Now()
		if err := sendActivationRequest(t.Ctx, "activation-expiry.example.com", 6*time.Second, http.StatusServiceUnavailable); err != nil {
			return err
		}
		if elapsed := time.Since(start); elapsed < 1500*time.Millisecond {
			return fmt.Errorf("503 after %v, want at least 1.5s of the 2s maxWait", elapsed)
		}
		after, err := scrapeActivationMetrics(t.Ctx, metrics)
		if err != nil {
			return err
		}
		if after.maxWait <= before.maxWait {
			return fmt.Errorf("max_wait count = %v, want more than %v", after.maxWait, before.maxWait)
		}
		return nil
	}, retry.Timeout(90*time.Second), retry.Delay(time.Second))
	waitForPendingRequests(t, metrics)

	// Requests to the cold Service are held, not failed, until a replica is ready. The deferred
	// cancel runs before fixture cleanup, even when a later check fails the test with Fatal.
	holdCtx, cancelHold := context.WithCancel(t.Ctx)
	held1 := startHeldRequest(holdCtx)
	defer func() {
		cancelHold()
		<-held1.done
	}()
	beforeOverload := waitForPendingRequests(t, metrics, held1)

	// The held request on port 80 fills the expiry route's maxPendingRequests of 1 for the shared
	// Service count across routes and Service ports, so another request through that route on port
	// 8080 fails fast as overloaded instead of being held.
	start := time.Now()
	assert.NoError(t, sendActivationRequest(t.Ctx, "activation-expiry.example.com", 5*time.Second, http.StatusServiceUnavailable))
	if elapsed := time.Since(start); elapsed >= 1500*time.Millisecond {
		t.Fatalf("overloaded 503 after %v, want it before the 2s maxWait", elapsed)
	}
	retry.UntilSuccessOrFail(t, func() error {
		afterOverload, err := scrapeActivationMetrics(t.Ctx, metrics)
		if err != nil {
			return err
		}
		if afterOverload.overloaded <= beforeOverload.overloaded {
			return fmt.Errorf("overloaded count = %v, want more than %v", afterOverload.overloaded, beforeOverload.overloaded)
		}
		assert.Equal(t, afterOverload.maxWait, beforeOverload.maxWait)
		return nil
	}, retry.Timeout(10*time.Second), retry.Delay(250*time.Millisecond))

	// The Service policy allows up to 8 held requests, so a second request on port 80 is also held.
	held2 := startHeldRequest(holdCtx)
	defer func() {
		cancelHold()
		<-held2.done
	}()
	waitForPendingRequests(t, metrics, held1, held2)

	scaleActivationBackend(t, 1)
	deadline := time.After(90 * time.Second)
	for _, held := range []*heldRequest{held1, held2} {
		select {
		case <-held.done:
			assert.NoError(t, held.err)
		case <-deadline:
			t.Fatal("held request did not complete after scaling up")
		}
	}
	waitForPendingRequests(t, metrics)
}

type heldRequest struct {
	err  error
	done chan struct{}
}

// startHeldRequest sends a cold-backend request in the background that should wait until a replica
// is ready. Cancel ctx and wait on done before exiting the test.
func startHeldRequest(ctx context.Context) *heldRequest {
	h := &heldRequest{done: make(chan struct{})}
	go func() {
		defer close(h.done)
		h.err = sendActivationRequest(ctx, "activation.example.com", 2*time.Minute, http.StatusOK)
	}()
	return h
}

// waitForPendingRequests polls until the pending gauge matches held (0 when no held requests are
// passed, or at least len(held) otherwise) and fails immediately if any held request finishes
// while the Service is scaled to zero.
func waitForPendingRequests(t base.Test, metrics string, held ...*heldRequest) activationMetrics {
	t.Helper()
	var sample activationMetrics
	retry.UntilSuccessOrFail(t, func() error {
		m, err := scrapeActivationMetrics(t.Ctx, metrics)
		if err != nil {
			return err
		}
		for _, h := range held {
			select {
			case <-h.done:
				t.Fatalf("request finished while scaled to zero (error: %v), want it held", h.err)
			default:
			}
		}
		if len(held) == 0 {
			if m.pending != 0 {
				return fmt.Errorf("%v held requests for %s, want 0", m.pending, activationBackend)
			}
		} else if m.pending < float64(len(held)) {
			return fmt.Errorf("%v held requests for %s, want at least %d", m.pending, activationBackend, len(held))
		}
		sample = m
		return nil
	}, retry.Timeout(30*time.Second), retry.Delay(250*time.Millisecond))
	return sample
}

// activationClient opens a new connection per request so a held request cannot block another.
var activationClient = &http.Client{Transport: &http.Transport{DisableKeepAlives: true}}

// sendActivationRequest sends one request through the shared Gateway without retrying and
// returns an error if no response arrived or its status is not want. Cancelling ctx aborts the
// request.
func sendActivationRequest(ctx context.Context, host string, timeout time.Duration, want int) error {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://"+base.BaseGateway.ResolvedAddress()+"/", nil)
	if err != nil {
		return err
	}
	req.Host = host
	resp, err := activationClient.Do(req)
	if err != nil {
		return fmt.Errorf("request to %s: %w", host, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != want {
		return fmt.Errorf("request to %s: status = %d, want %d", host, resp.StatusCode, want)
	}
	return nil
}

func scaleActivationBackend(t base.Test, replicas int32) {
	t.Helper()
	patch := fmt.Appendf(nil, `{"spec":{"replicas":%d}}`, replicas)
	_, err := t.TestInstallation.ClusterContext.Client.Kube().AppsV1().Deployments(base.Namespace).Patch(
		t.Ctx,
		activationBackend,
		types.MergePatchType,
		patch,
		metav1.PatchOptions{},
		"scale",
	)
	assert.NoError(t, err)
}

// gatewayMetricsURL port-forwards to the shared Gateway's stats port for the rest of the test.
func gatewayMetricsURL(t base.Test) string {
	t.Helper()
	forwarder, err := t.TestInstallation.StartPortForward(
		t.Ctx,
		portforward.WithResource(base.BaseGateway.Name, base.Namespace, "deployment"),
		portforward.WithRemotePort(gatewayStatsPort),
	)
	assert.NoError(t, err)
	testutils.Cleanup(t, forwarder.Close)
	return "http://" + forwarder.Address() + "/metrics"
}

// metricsClient bounds each metrics scrape so a stalled port-forward cannot hang a retry.
var metricsClient = &http.Client{Timeout: 5 * time.Second}

type activationMetrics struct {
	pending    float64
	maxWait    float64
	overloaded float64
}

// scrapeActivationMetrics fetches metricsURL once and sums activation samples for activationBackend.
func scrapeActivationMetrics(ctx context.Context, metricsURL string) (activationMetrics, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, metricsURL, nil)
	if err != nil {
		return activationMetrics{}, err
	}
	resp, err := metricsClient.Do(req)
	if err != nil {
		return activationMetrics{}, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return activationMetrics{}, fmt.Errorf("scrape %s: status = %d, want %d", metricsURL, resp.StatusCode, http.StatusOK)
	}
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return activationMetrics{}, err
	}
	backendLabel := `backend="` + activationBackend + "." + base.Namespace + ".svc."
	var out activationMetrics
	for line := range strings.SplitSeq(string(body), "\n") {
		if !strings.Contains(line, backendLabel) {
			continue
		}
		var target *float64
		switch {
		case strings.HasPrefix(line, `agentgateway_backend_activation_pending_requests{`):
			target = &out.pending
		case strings.HasPrefix(line, `agentgateway_backend_activation_requests_total{`) && strings.Contains(line, `outcome="max_wait"`):
			target = &out.maxWait
		case strings.HasPrefix(line, `agentgateway_backend_activation_requests_total{`) && strings.Contains(line, `outcome="overloaded"`):
			target = &out.overloaded
		default:
			continue
		}
		fields := strings.Fields(line)
		value, err := strconv.ParseFloat(fields[len(fields)-1], 64)
		if err != nil {
			return activationMetrics{}, fmt.Errorf("parse %q: %w", line, err)
		}
		*target += value
	}
	return out, nil
}
