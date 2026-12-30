package translator

import (
	"fmt"
	"time"

	"google.golang.org/protobuf/types/known/durationpb"
	infv1 "sigs.k8s.io/gateway-api-inference-extension/api/v1"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/api"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
)

// ApplyTimeouts applies timeouts to an agw route
func ApplyTimeouts(rule *gwv1.HTTPRouteRule, route *api.Route) error {
	if rule == nil || rule.Timeouts == nil {
		return nil
	}
	if route.TrafficPolicies == nil {
		route.TrafficPolicies = []*api.TrafficPolicySpec{}
	}
	var reqDur, beDur *durationpb.Duration

	if rule.Timeouts.Request != nil {
		d, err := time.ParseDuration(string(*rule.Timeouts.Request))
		if err != nil {
			return fmt.Errorf("failed to parse request timeout: %w", err)
		}
		if d != 0 {
			// "Setting a timeout to the zero duration (e.g. "0s") SHOULD disable the timeout"
			// However, agentgateway already defaults to no timeout, so only set for non-zero
			reqDur = durationpb.New(d)
		}
	}
	if rule.Timeouts.BackendRequest != nil {
		d, err := time.ParseDuration(string(*rule.Timeouts.BackendRequest))
		if err != nil {
			return fmt.Errorf("failed to parse backend request timeout: %w", err)
		}
		if d != 0 {
			// "Setting a timeout to the zero duration (e.g. "0s") SHOULD disable the timeout"
			// However, agentgateway already defaults to no timeout, so only set for non-zero
			beDur = durationpb.New(d)
		}
	}
	if reqDur != nil || beDur != nil {
		route.TrafficPolicies = append(route.TrafficPolicies, &api.TrafficPolicySpec{
			Kind: &api.TrafficPolicySpec_Timeout{
				Timeout: &api.Timeout{
					Request:        reqDur,
					BackendRequest: beDur,
				},
			},
		})
	}
	return nil
}

// ApplyRetries applies retries to an agw route
func ApplyRetries(rule *gwv1.HTTPRouteRule, route *api.Route) error {
	if rule == nil || rule.Retry == nil {
		return nil
	}
	if a := rule.Retry.Attempts; a != nil && *a == 0 {
		return nil
	}
	if route.TrafficPolicies == nil {
		route.TrafficPolicies = []*api.TrafficPolicySpec{}
	}
	tpRetry := &api.Retry{}
	if rule.Retry.Codes != nil {
		for _, c := range rule.Retry.Codes {
			tpRetry.RetryStatusCodes = append(tpRetry.RetryStatusCodes, int32(c)) //nolint:gosec // G115: HTTP status codes are always positive integers (100-599)
		}
	}
	if rule.Retry.Backoff != nil {
		if d, err := time.ParseDuration(string(*rule.Retry.Backoff)); err == nil {
			tpRetry.Backoff = durationpb.New(d)
		}
	}
	if rule.Retry.Attempts != nil {
		// Agentgateway stores this as a u8 so has a max of 255
		tpRetry.Attempts = new(int32(min(*rule.Retry.Attempts, 255))) //nolint:gosec // G115: kubebuilder validation ensures 0 <= value, safe for int32
	}
	route.TrafficPolicies = append(route.TrafficPolicies, &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_Retry{
			Retry: tpRetry,
		},
	})
	return nil
}

func GetStatus[I, IS any](spec I) IS {
	switch t := any(spec).(type) {
	case *gwv1.Gateway:
		return any(t.Status).(IS)
	case *gwv1.HTTPRoute:
		return any(t.Status).(IS)
	case *gwv1.GRPCRoute:
		return any(t.Status).(IS)
	case *gwv1.TCPRoute:
		return any(t.Status).(IS)
	case *gwv1.TLSRoute:
		return any(t.Status).(IS)
	case *gwv1.UDPRoute:
		return any(t.Status).(IS)
	case *gwv1.ListenerSet:
		return any(t.Status).(IS)
	case *agentgateway.AgentgatewayPolicy:
		return any(t.Status).(IS)
	case *agentgateway.AgentgatewayBackend:
		return any(t.Status).(IS)
	case *agentgateway.AgentgatewayModel:
		return any(t.Status).(IS)
	case *infv1.InferencePool:
		return any(t.Status).(IS)
	default:
		// For external resources (registered via extraGVKs), we don't introspect the object here.
		// Returning the zero status ensures we always enqueue a write when desired status is set.
		return ptr.Empty[IS]()
	}
}
