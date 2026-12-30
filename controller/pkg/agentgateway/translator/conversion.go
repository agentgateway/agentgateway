package translator

import (
	"cmp"
	"crypto/x509"
	"errors"
	"fmt"
	"maps"
	"strings"

	"github.com/agentgateway/krt"
	"github.com/agentgateway/krt/controllers"
	"google.golang.org/protobuf/types/known/durationpb"
	"istio.io/api/annotation"
	"istio.io/istio/pilot/pkg/model/kstatus"
	"istio.io/istio/pkg/config/host"
	"istio.io/istio/pkg/config/protocol"
	"istio.io/istio/pkg/config/schema/gvk"
	"istio.io/istio/pkg/log"
	certificatesv1 "k8s.io/api/certificates/v1"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	klabels "k8s.io/apimachinery/pkg/labels"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"
	gwv1b1 "sigs.k8s.io/gateway-api/apis/v1beta1"

	"github.com/agentgateway/agentgateway/api"
	apisettings "github.com/agentgateway/agentgateway/controller/api/settings"
	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/plugins"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/utils"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/reporter"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
	"github.com/agentgateway/agentgateway/controller/pkg/slices"
	"github.com/agentgateway/agentgateway/controller/pkg/util/sets"
	"github.com/agentgateway/agentgateway/controller/pkg/utils/kubeutils"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// ConvertHTTPRouteToAgw converts a HTTPRouteRule to an agentgateway HTTPRoute
func ConvertHTTPRouteToAgw(ctx RouteContext, r gwv1.HTTPRouteRule,
	obj *gwv1.HTTPRoute, pos int,
) (*api.Route, *reporter.RouteCondition) {
	res := &api.Route{
		// unique for route rule
		Key:  internalRouteRuleKey(obj, pos),
		Name: utils.RouteName(wellknown.HTTPRouteKind, obj.Namespace, obj.Name, r.Name),
		// filled in later
		ListenerKey: "",
		Hostnames:   convertHostnames(obj.Spec.Hostnames),
	}

	if err := processRouteMatches(&r, res); err != nil {
		return nil, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  "InvalidMatch",
			Message: fmt.Sprintf("failed to process route matches: %v", err),
		}
	}

	policies, mirrorErr, filterErr := BuildAgwTrafficPolicyFilters(ctx, obj.Namespace, r.Filters)
	if filterErr != nil {
		// A route without backends returns a 500 for the requests it matches, so an invalid filter fails closed.
		return res, filterErr
	}
	res.TrafficPolicies = policies

	if err := ApplyTimeouts(&r, res); err != nil {
		return nil, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  "TranslationError",
			Message: fmt.Sprintf("failed to apply builtin route timeout: %v", err),
		}
	}
	if err := ApplyRetries(&r, res); err != nil {
		return nil, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  "TranslationError",
			Message: fmt.Sprintf("failed to apply builtin route retries: %v", err),
		}
	}

	backends, backendErr, err := buildAgwHTTPDestination(ctx, r.BackendRefs, obj.Namespace, obj.Name)
	if err != nil {
		return nil, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  "BackendError",
			Message: fmt.Sprintf("failed to build backend destination: %v", err),
		}
	}
	res.Backends = backends

	return res, cmp.Or(mirrorErr, backendErr)
}

// Helper function to process route matches
func processRouteMatches(r *gwv1.HTTPRouteRule, res *api.Route) error {
	for _, match := range r.Matches {
		path, err := CreateAgwPathMatch(match)
		if err != nil {
			return fmt.Errorf("path match Error: %v", err)
		}

		headers, err := CreateAgwHeadersMatch(match)
		if err != nil {
			return fmt.Errorf("headers match Error: %v", err)
		}

		method, err := CreateAgwMethodMatch(match)
		if err != nil {
			return fmt.Errorf("method match Error: %v", err)
		}

		query, err := CreateAgwQueryMatch(match)
		if err != nil {
			return fmt.Errorf("query match Error: %v", err)
		}

		res.Matches = append(res.GetMatches(), &api.RouteMatch{
			Path:        path,
			Headers:     headers,
			Method:      method,
			QueryParams: query,
		})
	}
	return nil
}

// Helper function to convert hostnames
func convertHostnames(hostnames []gwv1.Hostname) []string {
	return slices.Map(hostnames, func(h gwv1.Hostname) string {
		return string(h)
	})
}

// ConvertTCPRouteToAgw converts a TCPRouteRule to an agentgateway TCPRoute
func ConvertTCPRouteToAgw(ctx RouteContext, r gwv1.TCPRouteRule,
	obj *gwv1.TCPRoute, pos int,
) (*api.TCPRoute, *reporter.RouteCondition) {
	res := &api.TCPRoute{
		// unique for route rule
		Key:         internalRouteRuleKey(obj, pos),
		Name:        utils.RouteName(wellknown.TCPRouteKind, obj.Namespace, obj.Name, r.Name),
		ListenerKey: "",
	}

	// Build TCP destinations
	route, backendErr, err := buildAgwTCPDestination(ctx, r.BackendRefs, obj.Namespace, wellknown.TCPRouteGVK)
	if err != nil {
		logger.Error("failed to translate tcp destination", "err", err)
		return nil, err
	}
	res.Backends = route

	return res, backendErr
}

// ConvertUDPRouteToAgw converts a UDPRouteRule to an agentgateway UDPRoute
func ConvertUDPRouteToAgw(ctx RouteContext, r gwv1.UDPRouteRule,
	obj *gwv1.UDPRoute, pos int,
) (*api.UDPRoute, *reporter.RouteCondition) {
	res := &api.UDPRoute{
		// unique for route rule
		Key:  internalRouteRuleKey(obj, pos),
		Name: utils.RouteName(wellknown.UDPRouteKind, obj.Namespace, obj.Name, r.Name),
	}

	route, backendErr, err := buildAgwTCPDestination(ctx, r.BackendRefs, obj.Namespace, wellknown.UDPRouteGVK)
	if err != nil {
		logger.Error("failed to translate udp destination", "err", err)
		return nil, err
	}
	res.Backends = route

	return res, backendErr
}

// trimRegexAnchors strips a leading ^ and trailing $ from a field regex. The service and method regexes are
// anchored to their own field, but are embedded in a larger path regex where the anchors would never match.
// The path regex is already full-match, so the anchors are redundant.
func trimRegexAnchors(re string) string {
	re = strings.TrimPrefix(re, "^")
	if strings.HasSuffix(re, "$") && !strings.HasSuffix(re, `\$`) {
		re = strings.TrimSuffix(re, "$")
	}
	return re
}

// ConvertGRPCRouteToAgw converts a GRPCRouteRule to an agentgateway HTTPRoute
func ConvertGRPCRouteToAgw(ctx RouteContext, r gwv1.GRPCRouteRule,
	obj *gwv1.GRPCRoute, pos int,
) (*api.Route, *reporter.RouteCondition) {
	res := &api.Route{
		// unique for route rule
		// Add .grpc suffix to distinguish from HTTP
		Key:         internalRouteRuleKey(obj, pos) + ".grpc",
		Name:        utils.RouteName(wellknown.GRPCRouteKind, obj.Namespace, obj.Name, r.Name),
		ListenerKey: "",
		Hostnames:   convertHostnames(obj.Spec.Hostnames),
	}

	// Convert GRPC matches to Agw format
	for _, match := range r.Matches {
		headers, err := CreateAgwGRPCHeadersMatch(match)
		if err != nil {
			logger.Error("failed to translate grpc header match", "err", err, "route_name", obj.Name, "route_ns", obj.Namespace)
			return nil, err
		}
		// For GRPC, we don't have path match in the traditional sense, so we'll derive it from method
		var path *api.PathMatch
		if match.Method != nil {
			// Convert GRPC method to path for routing purposes
			if ptr.OrEmpty(match.Method.Type) == gwv1.GRPCMethodMatchRegularExpression {
				// An omitted service or method matches any single path segment
				service, method := "[^/]+", "[^/]+"
				if match.Method.Service != nil {
					service = "(?:" + trimRegexAnchors(*match.Method.Service) + ")"
				}
				if match.Method.Method != nil {
					method = "(?:" + trimRegexAnchors(*match.Method.Method) + ")"
				}
				path = &api.PathMatch{Kind: &api.PathMatch_Regex{Regex: "/" + service + "/" + method}}
			} else if match.Method.Service != nil && match.Method.Method != nil {
				pathStr := fmt.Sprintf("/%s/%s", *match.Method.Service, *match.Method.Method)
				path = &api.PathMatch{Kind: &api.PathMatch_Exact{Exact: pathStr}}
			} else if match.Method.Service != nil {
				pathStr := fmt.Sprintf("/%s/", *match.Method.Service)
				path = &api.PathMatch{Kind: &api.PathMatch_PathPrefix{PathPrefix: pathStr}}
			} else if match.Method.Method != nil {
				// Convert wildcard to regex: "/*/{method}" becomes "/[^/]+/{method}"
				pathStr := fmt.Sprintf("/[^/]+/%s", *match.Method.Method)
				path = &api.PathMatch{Kind: &api.PathMatch_Regex{Regex: pathStr}}
			}
		}
		res.Matches = append(res.GetMatches(), &api.RouteMatch{
			Path:    path,
			Headers: headers,
			// note: the RouteMatch method field only applies for http methods
		})
	}
	if len(res.Matches) == 0 {
		// HTTPRoute defaults in the CRD itself, but GRPCRoute does not.
		// Agentgateway expects there to always be a match set.
		res.Matches = []*api.RouteMatch{{
			Path: &api.PathMatch{Kind: &api.PathMatch_PathPrefix{PathPrefix: "/"}},
		}}
	}

	policies, mirrorErr, filterErr := BuildAgwGRPCTrafficPolicies(ctx, obj.Namespace, r.Filters)
	if filterErr != nil {
		logger.Error("failed to translate grpc filter", "err", filterErr, "route_name", obj.Name, "route_ns", obj.Namespace)
		// A route without backends returns a 500 for the requests it matches, so an invalid filter fails closed.
		return res, filterErr
	}
	res.TrafficPolicies = policies

	route, backendErr, err := buildAgwGRPCDestination(ctx, r.BackendRefs, obj.Namespace)
	if err != nil {
		logger.Error("failed to translate grpc destination", "err", err, "route_name", obj.Name, "route_ns", obj.Namespace)
		return nil, err
	}
	res.Backends = route
	return res, cmp.Or(mirrorErr, backendErr)
}

// ConvertTLSRouteToAgw converts a TLSRouteRule to an agentgateway TCPRoute
func ConvertTLSRouteToAgw(ctx RouteContext, r gwv1.TLSRouteRule,
	obj *gwv1.TLSRoute, pos int,
) (*api.TCPRoute, *reporter.RouteCondition) {
	res := &api.TCPRoute{
		// unique for route rule
		Key:         internalRouteRuleKey(obj, pos) + ".tls",
		Name:        utils.RouteName(wellknown.TLSRouteKind, obj.Namespace, obj.Name, r.Name),
		ListenerKey: "",
	}

	// Build TLS destinations
	route, backendErr, err := buildAgwTLSDestination(ctx, r.BackendRefs, obj.Namespace)
	if err != nil {
		logger.Error("failed to translate tls destination", "err", err, "route_name", obj.Name, "route_ns", obj.Namespace)
		return nil, err
	}
	res.Backends = route

	// TLS Routes have hostnames in the spec (unlike TCP Routes)
	res.Hostnames = slices.Map(obj.Spec.Hostnames, func(e gwv1.Hostname) string {
		return string(e)
	})

	return res, backendErr
}

func internalRouteRuleKey(obj controllers.Object, pos int) string {
	key := utils.InternalRouteRuleKey(obj.GetNamespace(), obj.GetName(), pos)
	created := obj.GetCreationTimestamp()
	if created.IsZero() {
		return key
	}
	return fmt.Sprintf("%010d/%s", created.Unix(), key)
}

// buildAgwTCPDestination builds the backends of an L4 route of the given kind.
func buildAgwTCPDestination(
	ctx RouteContext,
	forwardTo []gwv1.BackendRef,
	ns string,
	routeKind schema.GroupVersionKind,
) ([]*api.RouteBackend, *reporter.RouteCondition, *reporter.RouteCondition) {
	if forwardTo == nil {
		return nil, nil, nil
	}

	var invalidBackendErr *reporter.RouteCondition
	var res []*api.RouteBackend
	for _, fwd := range forwardTo {
		dst, err := buildAgwDestination(ctx, gwv1.HTTPBackendRef{
			BackendRef: fwd,
			Filters:    nil, // TCP Routes don't have per-backend filters?
		}, ns, routeKind)
		if err != nil {
			logger.Error("error building agent gateway destination", "error", err)
			if isInvalidBackend(err) {
				invalidBackendErr = err
				// keep going, we will gracefully drop invalid backends
			} else {
				return nil, nil, err
			}
		}
		res = append(res, dst)
	}
	return res, invalidBackendErr, nil
}

func buildAgwTLSDestination(
	ctx RouteContext,
	forwardTo []gwv1.BackendRef,
	ns string,
) ([]*api.RouteBackend, *reporter.RouteCondition, *reporter.RouteCondition) {
	if forwardTo == nil {
		return nil, nil, nil
	}

	var invalidBackendErr *reporter.RouteCondition
	var res []*api.RouteBackend
	for _, fwd := range forwardTo {
		dst, err := buildAgwDestination(ctx, gwv1.HTTPBackendRef{
			BackendRef: fwd,
			Filters:    nil, // TLS Routes don't have per-backend filters
		}, ns, wellknown.TLSRouteGVK)
		if err != nil {
			logger.Error("error building agent gateway destination", "error", err)
			if isInvalidBackend(err) {
				invalidBackendErr = err
				// keep going, we will gracefully drop invalid backends
			} else {
				return nil, nil, err
			}
		}
		res = append(res, dst)
	}
	return res, invalidBackendErr, nil
}

// terminalFilterCombinationError creates a standardized error message for when multiple terminal filters are used together
func terminalFilterCombinationError(existingFilter, newFilter string) string {
	return fmt.Sprintf("Cannot combine multiple terminal filters: %s and %s are mutually exclusive. Only one terminal filter is allowed per route rule.", existingFilter, newFilter)
}

// BuildAgwTrafficPolicyFilters builds a list of agentgateway TrafficPolicySpec from a list of k8s gateway api HTTPRoute filters
// The first condition reports mirrors that were left out because their backend is invalid; the policies remain usable.
// The second reports a filter that cannot be enforced; no policies are returned and matching requests must be failed.
func BuildAgwTrafficPolicyFilters(
	ctx RouteContext,
	ns string,
	inputFilters []gwv1.HTTPRouteFilter,
) (policies []*api.TrafficPolicySpec, mirrorErr *reporter.RouteCondition, filterErr *reporter.RouteCondition) {
	var hasTerminalFilter bool
	var terminalFilterType string

	// Collect multiples of same-type filters to merge
	var mergedReqHdr *api.HeaderModifier
	var mergedRespHdr *api.HeaderModifier
	var mergedMirror []*api.RequestMirrors_Mirror
	for _, filter := range inputFilters {
		switch filter.Type {
		case gwv1.HTTPRouteFilterRequestHeaderModifier:
			h := CreateAgwHeadersFilter(filter.RequestHeaderModifier)
			if h == nil {
				continue
			}
			mergedReqHdr = mergeHeaderModifiers(mergedReqHdr, h)
		case gwv1.HTTPRouteFilterResponseHeaderModifier:
			h := CreateAgwResponseHeadersFilter(filter.ResponseHeaderModifier)
			if h == nil {
				continue
			}
			mergedRespHdr = mergeHeaderModifiers(mergedRespHdr, h)
		case gwv1.HTTPRouteFilterRequestRedirect:
			if hasTerminalFilter {
				return nil, nil, &reporter.RouteCondition{
					Type:    gwv1.RouteConditionAccepted,
					Status:  metav1.ConditionFalse,
					Reason:  gwv1.RouteReasonIncompatibleFilters,
					Message: terminalFilterCombinationError(terminalFilterType, "RequestRedirect"),
				}
			}
			h := CreateAgwRedirectFilter(filter.RequestRedirect)
			if h == nil {
				continue
			}
			policies = append(policies, &api.TrafficPolicySpec{Kind: &api.TrafficPolicySpec_RequestRedirect{RequestRedirect: h}})
			hasTerminalFilter = true
			terminalFilterType = "RequestRedirect"
		case gwv1.HTTPRouteFilterRequestMirror:
			h, err := CreateAgwMirrorFilter(ctx, filter.RequestMirror, ns, wellknown.HTTPRouteGVK)
			if err != nil {
				mirrorErr = cmp.Or(mirrorErr, err)
			} else {
				mergedMirror = append(mergedMirror, h)
			}
		case gwv1.HTTPRouteFilterURLRewrite:
			h := CreateAgwRewriteFilter(filter.URLRewrite)
			if h == nil {
				continue
			}
			policies = append(policies, &api.TrafficPolicySpec{Kind: &api.TrafficPolicySpec_UrlRewrite{UrlRewrite: h}})
		case gwv1.HTTPRouteFilterCORS:
			h := createAgwCorsFilter(filter.CORS)
			if h == nil {
				continue
			}
			policies = append(policies, h)
		case gwv1.HTTPRouteFilterExternalAuth:
			h, err := CreateAgwExternalAuthFilter(ctx, filter.ExternalAuth, ns, wellknown.HTTPRouteGVK)
			if err != nil {
				return nil, nil, err
			}
			policies = append(policies, h)
		case gwv1.HTTPRouteFilterExtensionRef:
			err := createAgwExtensionRefFilter(filter.ExtensionRef)
			if err != nil {
				return nil, nil, err
			}
		default:
			return nil, nil, &reporter.RouteCondition{
				Type:    gwv1.RouteConditionAccepted,
				Status:  metav1.ConditionFalse,
				Reason:  gwv1.RouteReasonIncompatibleFilters,
				Message: fmt.Sprintf("unsupported filter type %q", filter.Type),
			}
		}
	}
	// Append merged header modifiers at the end to avoid duplicates
	if mergedReqHdr != nil {
		policies = append(policies, &api.TrafficPolicySpec{Kind: &api.TrafficPolicySpec_RequestHeaderModifier{RequestHeaderModifier: mergedReqHdr}})
	}
	if mergedRespHdr != nil {
		policies = append(policies, &api.TrafficPolicySpec{Kind: &api.TrafficPolicySpec_ResponseHeaderModifier{ResponseHeaderModifier: mergedRespHdr}})
	}
	if mergedMirror != nil {
		policies = append(policies, &api.TrafficPolicySpec{Kind: &api.TrafficPolicySpec_RequestMirror{RequestMirror: &api.RequestMirrors{Mirrors: mergedMirror}}})
	}
	return policies, mirrorErr, nil
}

// BuildAgwBackendPolicyFilters builds a list of agentgateway BackendPolicySpec from a list of k8s gateway api HTTPRoute filters
// The first condition reports mirrors that were left out because their backend is invalid; the policies remain usable.
// The second reports a filter that cannot be enforced; no policies are returned and matching requests must be failed.
func BuildAgwBackendPolicyFilters(
	ctx RouteContext,
	ns string,
	inputFilters []gwv1.HTTPRouteFilter,
) (policies []*api.BackendPolicySpec, mirrorErr *reporter.RouteCondition, filterErr *reporter.RouteCondition) {
	var hasTerminalFilter bool
	var terminalFilterType string

	// Collect multiples of same-type filters to merge
	var mergedReqHdr *api.HeaderModifier
	var mergedRespHdr *api.HeaderModifier
	var mergedMirror []*api.RequestMirrors_Mirror
	for _, filter := range inputFilters {
		switch filter.Type {
		case gwv1.HTTPRouteFilterRequestHeaderModifier:
			h := CreateAgwHeadersFilter(filter.RequestHeaderModifier)
			if h == nil {
				continue
			}
			mergedReqHdr = mergeHeaderModifiers(mergedReqHdr, h)
		case gwv1.HTTPRouteFilterResponseHeaderModifier:
			h := CreateAgwResponseHeadersFilter(filter.ResponseHeaderModifier)
			if h == nil {
				continue
			}
			mergedRespHdr = mergeHeaderModifiers(mergedRespHdr, h)
		case gwv1.HTTPRouteFilterRequestRedirect:
			if hasTerminalFilter {
				return nil, nil, &reporter.RouteCondition{
					Type:    gwv1.RouteConditionAccepted,
					Status:  metav1.ConditionFalse,
					Reason:  gwv1.RouteReasonIncompatibleFilters,
					Message: terminalFilterCombinationError(terminalFilterType, "RequestRedirect"),
				}
			}
			h := CreateAgwRedirectFilter(filter.RequestRedirect)
			if h == nil {
				continue
			}
			policies = append(policies, &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_RequestRedirect{RequestRedirect: h}})
			hasTerminalFilter = true
			terminalFilterType = "RequestRedirect"
		case gwv1.HTTPRouteFilterRequestMirror:
			h, err := CreateAgwMirrorFilter(ctx, filter.RequestMirror, ns, wellknown.HTTPRouteGVK)
			if err != nil {
				mirrorErr = cmp.Or(mirrorErr, err)
			} else {
				mergedMirror = append(mergedMirror, h)
			}
		case gwv1.HTTPRouteFilterURLRewrite:
			h := CreateAgwRewriteFilter(filter.URLRewrite)
			if h == nil {
				continue
			}
			policies = append(policies, &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_UrlRewrite{UrlRewrite: h}})
		default:
			return nil, nil, &reporter.RouteCondition{
				Type:    gwv1.RouteConditionAccepted,
				Status:  metav1.ConditionFalse,
				Reason:  gwv1.RouteReasonIncompatibleFilters,
				Message: fmt.Sprintf("unsupported filter type %q", filter.Type),
			}
		}
	}
	// Append merged header modifiers at the end to avoid duplicates
	if mergedReqHdr != nil {
		policies = append(policies, &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_RequestHeaderModifier{RequestHeaderModifier: mergedReqHdr}})
	}
	if mergedRespHdr != nil {
		policies = append(policies, &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_ResponseHeaderModifier{ResponseHeaderModifier: mergedRespHdr}})
	}
	if mergedMirror != nil {
		policies = append(policies, &api.BackendPolicySpec{Kind: &api.BackendPolicySpec_RequestMirror{RequestMirror: &api.RequestMirrors{Mirrors: mergedMirror}}})
	}
	return policies, mirrorErr, nil
}

// mergeHeaderModifiers merges two api.HeaderModifier instances by concatenating their Add/Set/Remove lists.
// Later entries are applied after earlier ones by preserving order in the resulting slices.
func mergeHeaderModifiers(dst, src *api.HeaderModifier) *api.HeaderModifier {
	if src == nil {
		return dst
	}
	if dst == nil {
		// Create a copy of src to avoid mutating input
		out := &api.HeaderModifier{}
		if len(src.Add) > 0 {
			out.Add = append([]*api.Header{}, src.Add...)
		}
		if len(src.Set) > 0 {
			out.Set = append([]*api.Header{}, src.Set...)
		}
		if len(src.Remove) > 0 {
			out.Remove = append([]string{}, src.Remove...)
		}
		return out
	}
	if len(src.Add) > 0 {
		dst.Add = append(dst.Add, src.Add...)
	}
	if len(src.Set) > 0 {
		dst.Set = append(dst.Set, src.Set...)
	}
	if len(src.Remove) > 0 {
		dst.Remove = append(dst.Remove, src.Remove...)
	}
	return dst
}

func createAgwCorsFilter(cors *gwv1.HTTPCORSFilter) *api.TrafficPolicySpec {
	if cors == nil {
		return nil
	}
	return &api.TrafficPolicySpec{
		Kind: &api.TrafficPolicySpec_Cors{Cors: &api.CORS{
			AllowCredentials: ptr.OrEmpty(cors.AllowCredentials),
			AllowHeaders:     slices.Map(cors.AllowHeaders, func(h gwv1.HTTPHeaderName) string { return string(h) }),
			AllowMethods:     slices.Map(cors.AllowMethods, func(m gwv1.HTTPMethodWithWildcard) string { return string(m) }),
			AllowOrigins:     slices.Map(cors.AllowOrigins, func(o gwv1.CORSOrigin) string { return string(o) }),
			ExposeHeaders:    slices.Map(cors.ExposeHeaders, func(h gwv1.HTTPHeaderName) string { return string(h) }),
			MaxAge: &durationpb.Duration{
				Seconds: int64(cors.MaxAge),
			},
		}},
	}
}

func buildAgwHTTPDestination(
	ctx RouteContext,
	forwardTo []gwv1.HTTPBackendRef,
	ns string,
	routeName string,
) ([]*api.RouteBackend, *reporter.RouteCondition, *reporter.RouteCondition) {
	if forwardTo == nil {
		return nil, nil, nil
	}

	var invalidBackendErr *reporter.RouteCondition
	var res []*api.RouteBackend
	for _, fwd := range forwardTo {
		// Handle HTTPRoute backend refs as delegation (route group) references
		ref := NormalizeReference(fwd.Group, fwd.Kind, wellknown.ServiceGVK.GroupKind())
		if ref == wellknown.HTTPRouteGVK.GroupKind() {
			weight := int32(1)
			if fwd.Weight != nil {
				weight = *fwd.Weight
			}
			backendNs := ns
			if fwd.Namespace != nil {
				backendNs = string(*fwd.Namespace)
			}
			// distinct parents delegating to the same target do not share a group.
			res = append(res, &api.RouteBackend{
				Weight:        weight,
				RouteGroupKey: new(utils.InternalRouteGroupKey(ns, routeName, backendNs, string(fwd.Name))),
			})
			continue
		}
		dst, err := buildAgwDestination(ctx, fwd, ns, wellknown.HTTPRouteGVK)
		if err != nil {
			logger.Error("erroring building agent gateway destination", "error", err)
			if isInvalidBackend(err) {
				invalidBackendErr = err
				// keep going, we will gracefully drop invalid backends
			} else {
				return nil, nil, err
			}
		}
		if dst != nil {
			policies, mirrorErr, filterErr := BuildAgwBackendPolicyFilters(ctx, ns, fwd.Filters)
			if filterErr != nil {
				// Requests that select an unset backend receive a 500
				dst.Backend = nil
			}
			dst.BackendPolicies = policies
			invalidBackendErr = cmp.Or(filterErr, invalidBackendErr, mirrorErr)
		}
		res = append(res, dst)
	}
	return res, invalidBackendErr, nil
}

func buildAgwDestination(
	ctx RouteContext,
	to gwv1.HTTPBackendRef,
	ns string,
	k schema.GroupVersionKind,
) (*api.RouteBackend, *reporter.RouteCondition) {
	weight := int32(1) // default
	if to.Weight != nil {
		weight = *to.Weight
	}
	rb := &api.RouteBackend{
		Weight: weight,
	}
	ref := NormalizeReference(to.Group, to.Kind, wellknown.ServiceGVK.GroupKind())
	// check if the reference is allowed
	if toNs := to.Namespace; toNs != nil && string(*toNs) != ns {
		if !ctx.Grants.BackendAllowed(ctx.Krt, k, to.Name, *toNs, ns, ref, ctx.BackendRefGrantMode) {
			return rb, &reporter.RouteCondition{
				Type:    gwv1.RouteConditionResolvedRefs,
				Status:  metav1.ConditionFalse,
				Reason:  gwv1.RouteReasonRefNotPermitted,
				Message: fmt.Sprintf("backendRef %v/%v not accessible to a %s in namespace %q (missing a ReferenceGrant?)", *toNs, to.Name, k.Kind, ns),
			}
		}
	}
	backendRef, err := ctx.References.RouteBackend(ctx.Krt, ns, ref, to.Name, to.Namespace, to.Port)
	// Even in the error case, we still populate a partial backend
	rb.Backend = backendRef
	if err != nil {
		if backendErr, ok := errors.AsType[*plugins.BackendReferenceError](err); ok {
			switch backendErr.Reason {
			case plugins.BackendReferenceErrorReasonUnsupportedValue:
				return rb, &reporter.RouteCondition{
					Type:    gwv1.RouteConditionAccepted,
					Status:  metav1.ConditionFalse,
					Reason:  gwv1.RouteReasonUnsupportedValue,
					Message: backendErr.Message,
				}
			case plugins.BackendReferenceErrorReasonBackendNotFound:
				return rb, &reporter.RouteCondition{
					Type:    gwv1.RouteConditionResolvedRefs,
					Status:  metav1.ConditionFalse,
					Reason:  gwv1.RouteReasonBackendNotFound,
					Message: backendErr.Message,
				}
			case plugins.BackendReferenceErrorReasonInvalidKind:
				return rb, &reporter.RouteCondition{
					Type:    gwv1.RouteConditionResolvedRefs,
					Status:  metav1.ConditionFalse,
					Reason:  gwv1.RouteReasonInvalidKind,
					Message: backendErr.Message,
				}
			}
		}
		return rb, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionResolvedRefs,
			Status:  metav1.ConditionFalse,
			Reason:  gwv1.RouteReasonInvalidKind,
			Message: err.Error(),
		}
	}
	return rb, nil
}

// NormalizeReference applies Gateway API group/kind defaulting.
// If group or kind are nil/empty, it uses the default GroupKind's group/kind.
// Empty group is treated as "core" API group.
func NormalizeReference(group *gwv1.Group, kind *gwv1.Kind, defaultGK schema.GroupKind) schema.GroupKind {
	result := defaultGK

	if kind != nil && *kind != "" {
		result.Kind = string(*kind)
	}

	if group != nil {
		groupStr := string(*group)
		if groupStr == "" {
			// Empty group means "core" API group
			result.Group = ""
		} else {
			result.Group = groupStr
		}
	}

	return result
}

// ToInternalParentReference converts a gwv1.ParentReference to a TypedNamespacedName.
func ToInternalParentReference(p gwv1.ParentReference, localNamespace string, allowed sets.Set[schema.GroupKind]) (utils.TypedNamespacedName, error) {
	ref := NormalizeReference(p.Group, p.Kind, wellknown.GatewayGVK.GroupKind())
	if !allowed.Contains(ref) {
		return utils.TypedNamespacedName{}, fmt.Errorf("unsupported Parent: %v/%v", p.Group, p.Kind)
	}
	// Parent resolution keys omit the group, so built-in parent kinds are reserved.
	for _, builtin := range []schema.GroupKind{
		wellknown.GatewayGVK.GroupKind(), wellknown.ListenerSetGVK.GroupKind(),
		wellknown.ServiceGVK.GroupKind(), wellknown.ServiceEntryGVK.GroupKind(),
	} {
		if ref.Kind == builtin.Kind && ref.Group != builtin.Group {
			return utils.TypedNamespacedName{}, fmt.Errorf("unsupported Parent: %s: kind is reserved for group %q", ref, builtin.Group)
		}
	}
	return utils.TypedNamespacedName{
		Kind: ref.Kind,
		Name: string(p.Name),
		// Unset namespace means "same namespace"
		Namespace: defaultString(p.Namespace, localNamespace),
	}, nil
}

// ReferenceAllowed validates if a route can reference a specified parent based on rules like section, port, and hostnames.
// Returns a *ParentError if the reference violates any constraints or is disallowed.
// Returns nil if the reference is valid and permitted for the given route and ParentInfo.
func ReferenceAllowed(
	ctx RouteContext,
	parent *ParentInfo,
	routeKind schema.GroupVersionKind,
	parentRef ParentReference,
	hostnames []gwv1.Hostname,
	localNamespace string,
) *ParentError {
	if parent.ServiceKey != nil {
		// Service routes apply to requests from every client, so only the owner of the Service or of the
		// gateway serving it may attach them.
		if localNamespace != parent.ServiceKey.Namespace && localNamespace != parent.ParentGateway.Namespace {
			return &ParentError{
				Reason: ParentErrorNotAllowed,
				Message: fmt.Sprintf(
					"routes in namespace %q cannot attach to %s %s/%s; only routes in namespace %q or the namespace of its waypoint are allowed",
					localNamespace, parentRef.Kind, parentRef.Namespace, parentRef.Name, parent.ServiceKey.Namespace,
				),
			}
		}
		// Parent resolver already verified this referenced Service exists.
		if parentRef.Port != 0 && !slices.Contains(parent.ServicePorts, parentRef.Port) {
			return &ParentError{
				Reason:  ParentErrorNotAccepted,
				Message: fmt.Sprintf("port %v not found", parentRef.Port),
			}
		}
	} else if parentRef.Kind == wellknown.ServiceGVK.Kind {
		// check that the referenced svc exists
		key := parentRef.Namespace + "/" + parentRef.Name
		svc := ptr.Flatten(krt.FetchOne(ctx.Krt, ctx.Services, krt.FilterKey(key)))
		if svc == nil {
			return &ParentError{
				Reason:  ParentErrorNotAccepted,
				Message: fmt.Sprintf("parent service: %q not found", parentRef.Name),
			}
		}
	} else if parentRef.Kind == wellknown.ServiceEntryGVK.Kind {
		// check that the referenced svc entry exists
		key := parentRef.Namespace + "/" + parentRef.Name
		svcEntry := ptr.Flatten(krt.FetchOne(ctx.Krt, ctx.ServiceEntries, krt.FilterKey(key)))
		if svcEntry == nil {
			return &ParentError{
				Reason:  ParentErrorNotAccepted,
				Message: fmt.Sprintf("parent service entry: %q not found", parentRef.Name),
			}
		}
	} else {
		// First, check section and port apply. This must come first
		if parentRef.Port != 0 && parentRef.Port != parent.Port {
			return &ParentError{
				Reason:  ParentErrorNotAccepted,
				Message: fmt.Sprintf("port %v not found", parentRef.Port),
			}
		}
		if len(parentRef.SectionName) > 0 && parentRef.SectionName != parent.SectionName {
			return &ParentError{
				Reason:  ParentErrorNotAccepted,
				Message: fmt.Sprintf("sectionName %q not found", parentRef.SectionName),
			}
		}

		// This is a bi-directional wildcard match. Only one route hostname must
		// match for it to be allowed (but the others will be filtered at runtime).
		// If either is empty it is treated as a wildcard which always matches.
		if len(hostnames) == 0 {
			hostnames = []gwv1.Hostname{"*"}
		}
		if len(parent.Hostnames) > 0 {
			matched := false
			hostMatched := false
		out:
			for _, routeHostname := range hostnames {
				for _, parentHostNamespace := range parent.Hostnames {
					var parentNamespace, parentHostname string
					if strings.Contains(parentHostNamespace, "/") {
						spl := strings.Split(parentHostNamespace, "/")
						parentNamespace, parentHostname = spl[0], spl[1]
					} else {
						parentNamespace, parentHostname = "*", parentHostNamespace
					}

					hostnameMatch := host.Name(parentHostname).Matches(host.Name(routeHostname))
					namespaceMatch := parentNamespace == "*" || parentNamespace == localNamespace

					hostMatched = hostMatched || hostnameMatch
					if hostnameMatch && namespaceMatch {
						matched = true
						break out
					}
				}
			}
			if !matched {
				if hostMatched {
					return &ParentError{
						Reason: ParentErrorNotAllowed,
						Message: fmt.Sprintf(
							"hostnames matched parent hostname %q, but namespace %q is not allowed by the parent",
							parent.OriginalHostname, localNamespace,
						),
					}
				}
				return &ParentError{
					Reason: ParentErrorNoHostname,
					Message: fmt.Sprintf(
						"no hostnames matched parent hostname %q",
						parent.OriginalHostname,
					),
				}
			}
		}
	}

	// Also make sure this route kind is allowed
	matched := false
	for _, ak := range parent.AllowedKinds {
		if string(ak.Kind) == routeKind.Kind && ptr.OrDefault((*string)(ak.Group), gvk.GatewayClass.Group) == routeKind.Group {
			matched = true
			break
		}
	}
	if !matched {
		return &ParentError{
			Reason:  ParentErrorNotAllowed,
			Message: kindNotAllowedMessage(routeKind, parent, parentRef),
		}
	}
	return nil
}

// kindNotAllowedMessage names the rejecting parent and the kinds it does accept, e.g.
// "kind AgentgatewayModel is not allowed by ServiceEntry default/egress (allowed kinds: HTTPRoute, GRPCRoute)".
func kindNotAllowedMessage(routeKind schema.GroupVersionKind, parent *ParentInfo, parentRef ParentReference) string {
	target := fmt.Sprintf("%s %s/%s", parentRef.Kind, parentRef.Namespace, parentRef.Name)
	if parent.SectionName != "" {
		target += fmt.Sprintf(" listener %q", parent.SectionName)
	}
	allowed := make([]string, 0, len(parent.AllowedKinds))
	for _, ak := range parent.AllowedKinds {
		allowed = append(allowed, string(ak.Kind))
	}
	allowedText := "none"
	if len(allowed) > 0 {
		allowedText = strings.Join(allowed, ", ")
	}
	return fmt.Sprintf("kind %s is not allowed by %s (allowed kinds: %s)", routeKind.Kind, target, allowedText)
}

func extractParentReferenceInfo(ctx RouteContext, obj controllers.Object) []RouteParentReference {
	// Several collections resolve the parents of the same route, so use the precomputed ones.
	_, _, kind := GetCommonRouteInfo(obj)
	key := utils.TypedNamespacedName{Kind: kind.Kind, Namespace: obj.GetNamespace(), Name: obj.GetName()}
	if refs := krt.FetchOne(ctx.Krt, ctx.ParentRefs, krt.FilterKey(key.String())); refs != nil {
		return refs.Refs
	}
	return nil
}

func resolveParentReferenceInfo(ctx RouteContext, parents ParentResolver, obj controllers.Object) []RouteParentReference {
	routeRefs, hostnames, kind := GetCommonRouteInfo(obj)
	localNamespace := obj.GetNamespace()
	allowed := ctx.References.AllowedParentReferences
	var parentRefs []RouteParentReference
	for _, ref := range routeRefs {
		ir, err := ToInternalParentReference(ref, localNamespace, allowed)
		if err != nil {
			continue
		}
		pk := ParentReference{
			TypedNamespacedName: ir,
			SectionName:         ptr.OrEmpty(ref.SectionName),
			Port:                ptr.OrEmpty(ref.Port),
		}
		gk := ir
		currentParents := parents.ParentsFor(ctx.Krt, gk)
		appendParent := func(pr *ParentInfo, pk ParentReference) {
			bannedHostnames := sets.New[string]()
			for _, gw := range currentParents {
				if gw == pr {
					continue // do not ban ourself
				}
				if gw.Port != pr.Port {
					continue
				}
				if gw.Protocol != pr.Protocol {
					continue
				}
				bannedHostnames.Insert(gw.OriginalHostname)
			}
			deniedReason := ReferenceAllowed(ctx, pr, kind, pk, hostnames, localNamespace)

			rpi := RouteParentReference{
				ParentGateway:     pr.ParentGateway,
				ListenerKey:       pr.ListenerKey,
				ServiceKey:        pr.ServiceKey,
				Port:              pk.Port,
				InternalKind:      ir.Kind,
				Hostname:          pr.OriginalHostname,
				DeniedReason:      deniedReason,
				OriginalReference: ref,
				BannedHostnames:   bannedHostnames.Copy().Delete(pr.OriginalHostname),
				ParentKey:         ir,
				ParentSection:     pr.SectionName,
				Accepted:          deniedReason == nil,
			}
			parentRefs = append(parentRefs, rpi)
		}
		for _, gw := range currentParents {
			appendParent(gw, pk)
		}
	}
	// Ensure stable order
	slices.SortFunc(parentRefs, func(a, b RouteParentReference) int {
		return cmp.Or(
			strings.Compare(ParentRefString(a.OriginalReference), ParentRefString(b.OriginalReference)),
			strings.Compare(a.ListenerKey, b.ListenerKey),
			strings.Compare(ptr.OrEmpty(a.ServiceKey).String(), ptr.OrEmpty(b.ServiceKey).String()),
			strings.Compare(a.Hostname, b.Hostname),
		)
	})
	return parentRefs
}

// https://github.com/kubernetes-sigs/gateway-api/blob/cea484e38e078a2c1997d8c7a62f410a1540f519/apis/v1beta1/httproute_types.go#L207-L212
func isInvalidBackend(err *reporter.RouteCondition) bool {
	return err.Reason == gwv1.RouteReasonRefNotPermitted ||
		err.Reason == gwv1.RouteReasonBackendNotFound ||
		err.Reason == gwv1.RouteReasonInvalidKind
}

// ParentReference holds the parent key, section name and port for a parent reference.
type ParentReference struct {
	utils.TypedNamespacedName

	SectionName gwv1.SectionName
	Port        gwv1.PortNumber
}

func (p ParentReference) String() string {
	return p.TypedNamespacedName.String() + "/" + string(p.SectionName) + "/" + fmt.Sprint(p.Port)
}

type ParentInfo = plugins.ParentInfo

// RouteParentReference holds information about a route's parent reference
type RouteParentReference struct {
	// ListenerKey is the internal key of the listener resource created for this parent.
	ListenerKey string
	// ServiceKey (optionally) links a parent reference to an individual Service.
	ServiceKey *types.NamespacedName
	// Port is the parentRef port, scoping the route to one port. Zero means any port.
	Port gwv1.PortNumber
	// InternalKind is the Kind of the Parent
	InternalKind string
	// DeniedReason, if present, indicates why the reference was not valid
	DeniedReason *ParentError
	// OriginalReference contains the original reference
	OriginalReference gwv1.ParentReference
	// Hostname is the hostname match of the Parent, if any
	Hostname        string
	BannedHostnames sets.Set[string]
	ParentKey       utils.TypedNamespacedName
	ParentSection   gwv1.SectionName
	Accepted        bool
	ParentGateway   types.NamespacedName
	// Model-serving metadata populated when an AgentgatewayModel attaches to an
	// HTTPRoute rule. The existing model conversion still uses the resolved
	// Gateway listeners, while this key links it to the translated route backend.
	ModelRouterKey string
}

// FilteredReferences filters out references that are not accepted by the Parent.
func FilteredReferences(parents []RouteParentReference) []RouteParentReference {
	ret := make([]RouteParentReference, 0, len(parents))
	for _, p := range parents {
		if p.DeniedReason != nil {
			// We should filter this out
			continue
		}
		ret = append(ret, p)
	}
	// To ensure deterministic order, sort them
	return slices.SortFunc(ret, func(a, b RouteParentReference) int {
		if r := cmp.Compare(a.ListenerKey, b.ListenerKey); r != 0 {
			return r
		}
		if r := cmp.Compare(a.ParentGateway.Namespace, b.ParentGateway.Namespace); r != 0 {
			return r
		}
		return cmp.Compare(a.ParentGateway.Name, b.ParentGateway.Name)
	})
}

// IsManaged checks if a Gateway is managed (ie we create the Deployment and Service) or unmanaged.
// This is based on the address field of the spec. If address is set with a Hostname type, it should point to an existing
// Service that handles the gateway traffic. If it is not set, or refers to only a single IP, we will consider it managed and provision the Service.
// If there is an IP, we will set the `loadBalancerIP` type.
// While there is no defined standard for this in the API yet, it is tracked in https://github.com/kubernetes-sigs/gateway-api/issues/892.
// So far, this mirrors how out of clusters work (address set means to use existing IP, unset means to provision one),
// and there has been growing consensus on this model for in cluster deployments.
//
// Currently, the supported options are:
// * 1 Hostname value. This can be short Service name ingress, or FQDN ingress.ns.svc.cluster.local, example.com. If its a non-k8s FQDN it is a ServiceEntry.
// * 1 IP address. This is managed, with IP explicit
// * Nothing. This is managed, with IP auto assigned
//
// Not supported:
// Multiple hostname/IP - It is feasible but preference is to create multiple Gateways. This would also break the 1:1 mapping of GW:Service
// Mixed hostname and IP - doesn't make sense; user should define the IP in service
// NamedAddress - Service has no concept of named address. For cloud's that have named addresses they can be configured by annotations,
//
//	which users can add to the Gateway.
//
// If manual deployments are disabled, IsManaged() always returns true.
func IsManaged(gw *gwv1.GatewaySpec) bool {
	//if !features.EnableGatewayAPIManualDeployment {
	//	return true
	//}
	if len(gw.Addresses) == 0 {
		return true
	}
	if len(gw.Addresses) > 1 {
		return false
	}
	if t := gw.Addresses[0].Type; t == nil || *t == gwv1.IPAddressType {
		return true
	}
	return false
}

func ExtractGatewayServices(kgw *gwv1.Gateway) ([]string, *reporter.RouteCondition) {
	if IsManaged(&kgw.Spec) {
		return []string{kubeutils.ServiceFQDN(kgw.ObjectMeta)}, nil
	}
	gatewayServices := []string{}
	skippedAddresses := []string{}
	for _, addr := range kgw.Spec.Addresses {
		if addr.Type != nil && *addr.Type != gwv1.HostnameAddressType {
			// We only support HostnameAddressType. Keep track of invalid ones so we can Report in status.
			skippedAddresses = append(skippedAddresses, addr.Value)
			continue
		}
		// TODO: For now we are using Addresses. There has been some discussion of allowing inline
		// parameters on the class field like a URL, in which case we will probably just use that. See
		// https://github.com/kubernetes-sigs/gateway-api/pull/614
		fqdn := addr.Value
		if !strings.Contains(fqdn, ".") {
			// Short name, expand it
			fqdn = kubeutils.ServiceFQDN(kgw.ObjectMeta)
		}
		gatewayServices = append(gatewayServices, fqdn)
	}
	if len(skippedAddresses) > 0 {
		// Give error but return services, this is a soft failure
		return gatewayServices, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  gwv1.RouteReasonUnsupportedValue,
			Message: fmt.Sprintf("only Hostname is supported, ignoring %v", skippedAddresses),
		}
	}
	if _, f := kgw.Annotations[annotation.NetworkingServiceType.Name]; f {
		// Give error but return services, this is a soft failure
		// Remove entirely in 1.20
		return gatewayServices, &reporter.RouteCondition{
			Type:    gwv1.RouteConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  gwv1.RouteReasonUnsupportedValue,
			Message: fmt.Sprintf("annotation %v is deprecated, use Spec.Infrastructure.Routeability", annotation.NetworkingServiceType.Name),
		}
	}
	return gatewayServices, nil
}

// BuildListener translates a k8s Gateway to an internal listener representation.
func BuildListener(
	ctx krt.HandlerContext,
	secrets krt.Collection[*corev1.Secret],
	configMaps krt.Collection[*corev1.ConfigMap],
	clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle],
	grants ReferenceGrants,
	references plugins.ReferenceTypes,
	backendRefGrantMode apisettings.BackendRefGrantMode,
	namespaces krt.Collection[*corev1.Namespace],
	obj controllers.Object,
	status []gwv1.ListenerStatus,
	gw gwv1.GatewaySpec,
	l gwv1.Listener,
	listenerIndex int,
	portErr error,
	forListenerSet bool,
	modelKinds []schema.GroupVersionKind,
) ([]string, *TLSInfo, ListenerFilterResult, []gwv1.ListenerStatus, bool) {
	listenerConditions := map[string]*Condition{
		string(gwv1.ListenerConditionAccepted): {
			Reason:  string(gwv1.ListenerReasonAccepted),
			Message: "No errors found",
		},
		string(gwv1.ListenerConditionProgrammed): {
			Reason:  string(gwv1.ListenerReasonProgrammed),
			Message: "No errors found",
		},
		string(gwv1.ListenerConditionConflicted): {
			Reason:  string(gwv1.ListenerReasonNoConflicts),
			Message: "No errors found",
			Status:  kstatus.StatusFalse,
		},
		string(gwv1.ListenerConditionResolvedRefs): {
			Reason:  string(gwv1.ListenerReasonResolvedRefs),
			Message: "No errors found",
		},
	}

	ok := true
	gwFrontendTLS, gwBackendTLS := resolveGatewayTLS(l.Port, gw.TLS)
	tlsInfo, err := buildTLS(ctx, secrets, configMaps, clusterTrustBundles, grants, gwFrontendTLS, l.TLS, obj)
	var backendTLSErr *ConfigError
	if err == nil {
		// Resolve backend client cert references for status/reporting. Actual backend TLS behavior
		// is implemented outside this repo.
		backendTLSErr = resolveGatewayBackendTLS(ctx, secrets, grants, gwBackendTLS, obj)
		if backendTLSErr != nil {
			listenerConditions[string(gwv1.ListenerConditionResolvedRefs)].Error = backendTLSErr
		}
	}
	if tlsInfo != nil && (err == nil || tlsInfo != dummyTls) {
		// If there were no other errors or errors were not critical (e.g., tlsInfo != dummyTls) also check the Key/Cert are actually valid
		validationErr := validateTLS(tlsInfo)
		if validationErr != nil {
			err = validationErr
			tlsInfo = dummyTls
		}
	}
	if err != nil {
		// We encountered some issues in the TLS configuration, but those error may not be fatal, so listener may still work.
		// In this case we only report ResolvedRefs condition as false to indicate that there were some issues with the certificates.
		listenerConditions[string(gwv1.ListenerConditionResolvedRefs)].Error = err
	}

	if err != nil && tlsInfo == dummyTls {
		// If the tlsInfo is dummyTls info, it indicates that issues with the TLS configuration are fatal and the listener is not usable.
		// In this case report all Accepted and Programmed conditions as false to indicate that the issues are fatal.
		if forListenerSet {
			listenerConditions[string(gwv1.ListenerConditionAccepted)].Error = &ConfigError{
				Reason:  string(gwv1.ListenerSetReasonListenersNotValid),
				Message: err.Message,
			}
		} else if err.Reason == InvalidTLSCA ||
			err.Reason == InvalidTLSCAKind ||
			(err.Reason == string(gwv1.ListenerReasonRefNotPermitted) && strings.HasPrefix(err.Message, "caCertificateRef")) {
			listenerConditions[string(gwv1.ListenerConditionAccepted)].Error = &ConfigError{
				Reason:  string(gwv1.ListenerReasonNoValidCACertificate),
				Message: err.Message,
			}
		}
		listenerConditions[string(gwv1.ListenerConditionProgrammed)].Error = &ConfigError{
			Reason:  string(gwv1.ListenerReasonInvalid),
			Message: "Bad TLS configuration",
		}
		ok = false
	}

	if portErr != nil {
		listenerConditions[string(gwv1.ListenerConditionAccepted)].Error = &ConfigError{
			Reason:  string(gwv1.ListenerReasonUnsupportedProtocol),
			Message: portErr.Error(),
		}
		ok = false
	}

	hostnames := buildHostnameMatch(ctx, obj.GetNamespace(), namespaces, l)
	// TODO: do we need this?
	_, perr := listenerProtocolToAgw(l.Protocol)
	if perr != nil {
		listenerConditions[string(gwv1.ListenerConditionAccepted)].Error = &ConfigError{
			Reason:  string(gwv1.ListenerReasonUnsupportedProtocol),
			Message: perr.Error(),
		}
		ok = false
	}

	parentGVK := wellknown.GatewayGVK
	if forListenerSet {
		parentGVK = wellknown.ListenerSetGVK
	}
	filterCtx := RouteContext{Krt: ctx, Grants: grants, References: references, BackendRefGrantMode: backendRefGrantMode}
	filterPolicies, filterCondition, filterErr := buildListenerFilterPolicies(filterCtx, l.Filters, obj.GetNamespace(), parentGVK)
	filterResult := ListenerFilterResult{Policies: filterPolicies}
	if filterErr != nil {
		filterResult.Error = filterErr.Message
		listenerConditions[string(filterCondition)].Error = filterErr
		listenerConditions[string(gwv1.ListenerConditionProgrammed)].Error = &ConfigError{
			Reason:  string(gwv1.ListenerReasonInvalid),
			Message: filterErr.Message,
		}
		ok = false
	}

	updatedStatus := reportListenerCondition(listenerIndex, l, obj, status, listenerConditions, modelKinds)
	return hostnames, tlsInfo, filterResult, updatedStatus, ok
}

// ListenerFilterResult is the translation of a listener's filters.
type ListenerFilterResult struct {
	Policies []*api.TrafficPolicySpec
	// Error is set if the filters could not be translated.
	Error string
}

// buildListenerFilterPolicies translates the listener's filters into inline listener policies, which run before route
// selection. On failure, it returns the listener condition to report the error on.
func buildListenerFilterPolicies(
	ctx RouteContext,
	filters *gwv1.ListenerFilters,
	ns string,
	k schema.GroupVersionKind,
) ([]*api.TrafficPolicySpec, gwv1.ListenerConditionType, *ConfigError) {
	if filters == nil {
		return nil, "", nil
	}
	var policies []*api.TrafficPolicySpec
	for i, f := range filters.Requests {
		if f.Type != gwv1.ListenerFilterExternalAuth {
			return nil, gwv1.ListenerConditionAccepted, &ConfigError{
				Reason:  string(gwv1.ListenerReasonUnsupportedValue),
				Message: fmt.Sprintf("filters.requests[%d]: unsupported listener filter type %q", i, f.Type),
			}
		}
		if len(policies) > 0 {
			return nil, gwv1.ListenerConditionAccepted, &ConfigError{
				Reason:  "InvalidListenerFilter",
				Message: fmt.Sprintf("filters.requests[%d]: at most one ExternalAuth listener filter is supported", i),
			}
		}
		pol, err := CreateAgwExternalAuthFilter(ctx, f.ExternalAuth, ns, k)
		if err != nil {
			reason := "InvalidListenerFilterRef"
			if err.Reason == gwv1.RouteReasonRefNotPermitted {
				reason = string(gwv1.ListenerReasonRefNotPermitted)
			}
			return nil, gwv1.ListenerConditionResolvedRefs, &ConfigError{
				Reason:  reason,
				Message: fmt.Sprintf("filters.requests[%d]: %s", i, err.Message),
			}
		}
		policies = append(policies, pol)
	}
	return policies, "", nil
}

func resolveGatewayTLS(port gwv1.PortNumber, gw *gwv1.GatewayTLSConfig) (*gwv1.TLSConfig, *gwv1.GatewayBackendTLS) {
	if gw == nil {
		return nil, nil
	}
	var frontendTLS *gwv1.TLSConfig
	if gw.Frontend != nil {
		f := gw.Frontend
		pp := slices.FindFunc(f.PerPort, func(portConfig gwv1.TLSPortConfig) bool {
			return portConfig.Port == port
		})
		if pp != nil {
			frontendTLS = &pp.TLS
		} else {
			frontendTLS = &f.Default
		}
	}
	return frontendTLS, gw.Backend
}

var supportedProtocols = sets.New(
	gwv1.HTTPProtocolType,
	gwv1.HTTPSProtocolType,
	gwv1.TLSProtocolType,
	gwv1.TCPProtocolType,
	gwv1.UDPProtocolType,
	gwv1.ProtocolType(protocol.HBONE))

func listenerProtocolToAgw(p gwv1.ProtocolType) (string, error) {
	switch p {
	// Standard protocol types
	case gwv1.HTTPProtocolType:
		return string(p), nil
	case gwv1.HTTPSProtocolType:
		return string(p), nil
	case gwv1.TLSProtocolType, gwv1.TCPProtocolType, gwv1.UDPProtocolType:
		return string(p), nil
	case gwv1.ProtocolType(protocol.HBONE):
		return string(p), nil
	}
	up := gwv1.ProtocolType(strings.ToUpper(string(p)))
	if supportedProtocols.Contains(up) {
		return "", fmt.Errorf("protocol %q is unsupported. hint: %q (uppercase) may be supported", p, up)
	}
	return "", fmt.Errorf("protocol %q is unsupported", p)
}

// ListenerProtocolAndTLSConfig maps a Gateway listener to its agentgateway protocol and
// TLS configuration. The final return is false when the listener cannot be programmed,
// either because the protocol is unsupported or because it requires TLS that is missing.
func ListenerProtocolAndTLSConfig(obj *GatewayListener) (api.Protocol, *api.TLSConfig, bool) {
	var tlsConfig *api.TLSConfig

	// Build TLS config if needed
	if obj.TLSInfo != nil {
		tlsConfig = &api.TLSConfig{
			Cert:       obj.TLSInfo.Cert,
			PrivateKey: obj.TLSInfo.Key,
		}
		if obj.TLSInfo.IstioWorkloadCert {
			tlsConfig.CertificateSource = api.TLSConfig_ISTIO_WORKLOAD
		} else if obj.TLSInfo.DynamicCA {
			tlsConfig.CertificateSource = api.TLSConfig_DYNAMIC_CA
		} else if obj.TLSInfo.Spiffe {
			tlsConfig.CertificateSource = api.TLSConfig_SPIFFE
			tlsConfig.SpiffeAdditionalTrustDomains = obj.TLSInfo.SpiffeAdditionalTrustDomains
		}
		if len(obj.TLSInfo.CaCert) > 0 {
			tlsConfig.Root = obj.TLSInfo.CaCert
		}
		if obj.TLSInfo.IstioMutual {
			tlsConfig.Root = nil
			tlsConfig.MtlsMode = api.TLSConfig_STRICT
		} else if obj.TLSInfo.IstioWorkloadCert {
			tlsConfig.MtlsMode = api.TLSConfig_DISABLE
		} else if obj.TLSInfo.Spiffe {
			tlsConfig.MtlsMode = api.TLSConfig_STRICT
		} else if obj.TLSInfo.MtlsFallbackEnabled {
			tlsConfig.MtlsMode = api.TLSConfig_ALLOW_INSECURE_FALLBACK
		}
	}

	switch obj.ParentInfo.Protocol {
	case gwv1.HTTPProtocolType:
		return api.Protocol_HTTP, nil, true
	case gwv1.HTTPSProtocolType:
		if tlsConfig == nil {
			return api.Protocol_HTTPS, nil, false // TLS required but not configured
		}
		return api.Protocol_HTTPS, tlsConfig, true
	case gwv1.TLSProtocolType:
		if tlsConfig == nil {
			if obj.ParentInfo.TLSPassthrough {
				// For passthrough, we don't want TLS config
				return api.Protocol_TLS, nil, true
			} else {
				// TLS required but not configured
				return api.Protocol_TLS, nil, false
			}
		}
		return api.Protocol_TLS, tlsConfig, true
	case gwv1.TCPProtocolType:
		return api.Protocol_TCP, nil, true
	case gwv1.UDPProtocolType:
		return api.Protocol_UDP, nil, true
	case gwv1.ProtocolType(protocol.HBONE):
		return api.Protocol_HBONE, nil, true
	default:
		return api.Protocol_HTTP, nil, false // Unsupported protocol
	}
}

// BindProtocol maps a Gateway listener protocol to the protocol of the bind it shares
// with the other listeners on its port.
func BindProtocol(p gwv1.ProtocolType) api.Bind_Protocol {
	switch p {
	case gwv1.HTTPProtocolType:
		return api.Bind_HTTP
	case gwv1.HTTPSProtocolType, gwv1.TLSProtocolType:
		return api.Bind_TLS
	case gwv1.TCPProtocolType:
		return api.Bind_TCP
	case gwv1.UDPProtocolType:
		return api.Bind_UDP
	case gwv1.ProtocolType(protocol.HBONE):
		// The bind protocol is not used for HBONE_GATEWAY in the data plane;
		// the actual inner protocol is determined at runtime from the other
		// listeners on the same port. Return HTTP as a placeholder.
		return api.Bind_HTTP
	default:
		return api.Bind_HTTP
	}
}

// TunnelProtocol maps a Gateway listener protocol to its tunnel protocol.
// HBONE listeners use HBONE_GATEWAY mode: the proxy terminates inbound HBONE
// and routes CONNECT requests to local binds.
func TunnelProtocol(p gwv1.ProtocolType) api.Bind_TunnelProtocol {
	switch p {
	case gwv1.ProtocolType(protocol.HBONE):
		return api.Bind_HBONE_GATEWAY
	default:
		return api.Bind_DIRECT
	}
}

// dummyTls is a sentinel value to send to agentgateway to signal that it should reject TLS connects due to invalid config
var dummyTls = &TLSInfo{
	Cert: []byte("invalid"),
	Key:  []byte("invalid"),
}

const (
	gatewayTLSTerminateModeKey          = "gateway.istio.io/tls-terminate-mode"
	agentgatewayTLSCertificateSourceKey = "agentgateway.dev/tls-certificate-source"
	// Comma-separated federated trust domains accepted for inbound client SVIDs. Only valid on a
	// listener whose certificate source is SPIFFE; the local trust domain is always implicit.
	agentgatewaySpiffeAdditionalTrustDomainsKey = "agentgateway.dev/spiffe-additional-trust-domains"
)

// parseAdditionalTrustDomains splits a comma-separated trust-domain list, trimming whitespace and
// dropping empty entries. (Ordering/duplication are not semantically meaningful end-to-end; the dataplane canonicalizes.)
func parseAdditionalTrustDomains(csv string) []string {
	if csv == "" {
		return nil
	}
	var out []string
	for part := range strings.SplitSeq(csv, ",") {
		if td := strings.TrimSpace(part); td != "" {
			out = append(out, td)
		}
	}
	return out
}

func updateError(statusErr *ConfigError, newErr *ConfigError) *ConfigError {
	if statusErr == nil {
		return newErr
	}
	return statusErr
}

// bundleCaCertificates takes a list of CA references, resolves them and returns a bundle of CA certificates in PEM format.
// It's important to keep in mind that this function may return partial error - some references may be valid, while others
// are not. This function will bundle valid CAs together, but will still return an error if any of the references are invalid.
func bundleCaCertificates(
	ctx krt.HandlerContext,
	secrets krt.Collection[*corev1.Secret],
	configMaps krt.Collection[*corev1.ConfigMap],
	clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle],
	grants ReferenceGrants,
	gw controllers.Object,
	caCertRefs []gwv1.ObjectReference,
) ([]byte, *ConfigError) {
	namespace := gw.GetNamespace()
	caPool := x509.NewCertPool()
	var caBundle []byte
	var statusErr *ConfigError

	for _, ref := range caCertRefs {
		cred, err := buildCaCertificateReference(ctx, ref, gw, configMaps, clusterTrustBundles, secrets)
		if err != nil {
			statusErr = updateError(statusErr, err)
			continue
		}

		if !caPool.AppendCertsFromPEM(cred.Info.CaCert) {
			statusErr = updateError(statusErr, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference %v, the bundle is malformed", cred.Source),
			})
			continue
		}

		sameNamespace := cred.Source.Namespace == namespace
		if !sameNamespace && !grants.referenceAllowed(
			ctx,
			GvkFromObject(gw).GroupKind(),
			gwv1.Namespace(namespace),
			NormalizeReference(&ref.Group, &ref.Kind, schema.GroupKind{}),
			gwv1.Namespace(cred.Source.Namespace),
			cred.Source.Name,
		) {
			statusErr = updateError(statusErr, &ConfigError{
				Reason: InvalidListenerRefNotPermitted,
				Message: fmt.Sprintf(
					"caCertificateRef %v/%v not accessible to a Gateway in namespace %q (missing a ReferenceGrant?)",
					cred.Source.Namespace, ref.Name, namespace,
				),
			})
			continue
		}

		if len(caBundle) > 0 {
			caBundle = append(caBundle, '\n')
		}
		caBundle = append(caBundle, cred.Info.CaCert...)
	}
	return caBundle, statusErr
}

func buildTLS(
	ctx krt.HandlerContext,
	secrets krt.Collection[*corev1.Secret],
	configMaps krt.Collection[*corev1.ConfigMap],
	clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle],
	grants ReferenceGrants,
	gatewayTLS *gwv1.TLSConfig,
	tls *gwv1.ListenerTLSConfig,
	gw controllers.Object,
) (*TLSInfo, *ConfigError) {
	if tls == nil {
		return nil, nil
	}
	mode := gwv1.TLSModeTerminate
	if tls.Mode != nil {
		mode = *tls.Mode
	}
	namespace := gw.GetNamespace()
	switch mode {
	case gwv1.TLSModeTerminate:
		if tls.Options != nil {
			terminateMode := tls.Options[gatewayTLSTerminateModeKey]
			if tls.Options[agentgatewayTLSCertificateSourceKey] == "SPIFFE" {
				if terminateMode != "" {
					return dummyTls, &ConfigError{
						Reason:  InvalidTLS,
						Message: fmt.Sprintf("TLS certificate source SPIFFE cannot be combined with the %s termination mode", terminateMode),
					}
				} else if gatewayTLS != nil && gatewayTLS.Validation != nil && len(gatewayTLS.Validation.CACertificateRefs) > 0 {
					return dummyTls, &ConfigError{
						Reason:  InvalidTLSCA,
						Message: "GatewayTLSConfig validation caCertificateRefs cannot be configured with SPIFFE TLS certificate source",
					}
				} else if len(tls.CertificateRefs) > 0 {
					return dummyTls, &ConfigError{
						Reason:  InvalidTLS,
						Message: "certificateRefs cannot be configured with SPIFFE TLS certificate source",
					}
				}
				return &TLSInfo{
					Spiffe:                       true,
					SpiffeAdditionalTrustDomains: parseAdditionalTrustDomains(string(tls.Options[agentgatewaySpiffeAdditionalTrustDomainsKey])),
				}, nil
			}
			// Accepted trust domains only make sense when the identity is SPIFFE-sourced.
			if tls.Options[agentgatewaySpiffeAdditionalTrustDomainsKey] != "" {
				return dummyTls, &ConfigError{
					Reason:  InvalidTLS,
					Message: fmt.Sprintf("%s is only valid when %s is SPIFFE", agentgatewaySpiffeAdditionalTrustDomainsKey, agentgatewayTLSCertificateSourceKey),
				}
			}
			switch terminateMode {
			case "ISTIO_SIMPLE":
				return &TLSInfo{IstioWorkloadCert: true}, nil
			case "ISTIO_MUTUAL":
				return &TLSInfo{IstioWorkloadCert: true, IstioMutual: true}, nil
			}
		}

		// Important: all failures MUST include dummyTls, as this is the signal to the dataplane to actually do TLS (but fail)
		if len(tls.CertificateRefs) != 1 {
			// This is required in the API, should be rejected in validation
			return dummyTls, &ConfigError{Reason: InvalidTLS, Message: "exactly 1 certificateRefs should be present for TLS termination"}
		}
		secretRef := types.NamespacedName{
			Name:      string(tls.CertificateRefs[0].Name),
			Namespace: ptr.OrDefault((*string)(tls.CertificateRefs[0].Namespace), namespace),
		}
		// If we are going to send a cert, validate we can access it
		sameNamespace := secretRef.Namespace == namespace
		objectKind := GvkFromObject(gw)
		if !sameNamespace && !grants.SecretAllowed(ctx, objectKind, secretRef, namespace) {
			return dummyTls, &ConfigError{
				Reason: InvalidListenerRefNotPermitted,
				Message: fmt.Sprintf(
					"certificateRef %v/%v not accessible to a Gateway in namespace %q (missing a ReferenceGrant?)",
					tls.CertificateRefs[0].Name, secretRef.Namespace, namespace,
				),
			}
		}
		tlsRes, err := buildSecretReference(ctx, tls.CertificateRefs[0], gw, secrets)
		if err != nil {
			return dummyTls, err
		}

		dynamicCA := tls.Options != nil && tls.Options[agentgatewayTLSCertificateSourceKey] == "DYNAMIC_CA"
		if dynamicCA && gatewayTLS != nil && gatewayTLS.Validation != nil && len(gatewayTLS.Validation.CACertificateRefs) > 0 {
			return dummyTls, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: "GatewayTLSConfig validation caCertificateRefs cannot be configured with DYNAMIC_CA TLS certificate source",
			}
		}

		if gatewayTLS != nil && gatewayTLS.Validation != nil && len(gatewayTLS.Validation.CACertificateRefs) > 0 {
			// TODO: add 'Mode'
			caBundle, err := bundleCaCertificates(ctx, secrets, configMaps, clusterTrustBundles, grants, gw, gatewayTLS.Validation.CACertificateRefs)
			if caBundle == nil && err != nil {
				return dummyTls, err
			}
			tlsRes.Info.CaCert = caBundle
			if gatewayTLS.Validation.Mode == gwv1.AllowInsecureFallback {
				tlsRes.Info.MtlsFallbackEnabled = true
			}
			return &tlsRes.Info, err
		}
		if dynamicCA {
			tlsRes.Info.DynamicCA = true
		}
		return &tlsRes.Info, nil
	case gwv1.TLSModePassthrough:
		// Handled outside of this function. This only handles termination
		return nil, nil
	}
	return nil, nil
}

func resolveGatewayBackendTLS(
	ctx krt.HandlerContext,
	secrets krt.Collection[*corev1.Secret],
	grants ReferenceGrants,
	backendTLS *gwv1.GatewayBackendTLS,
	gw controllers.Object,
) *ConfigError {
	if backendTLS == nil || backendTLS.ClientCertificateRef == nil {
		return nil
	}
	tlsRes, err := buildSecretReference(ctx, *backendTLS.ClientCertificateRef, gw, secrets)
	if err != nil {
		return &ConfigError{
			Reason:  string(gwv1.GatewayReasonInvalidClientCertificateRef),
			Message: err.Message,
		}
	}

	namespace := gw.GetNamespace()
	if tlsRes.Source.Namespace != namespace && !grants.SecretAllowed(ctx, GvkFromObject(gw), tlsRes.Source, namespace) {
		return &ConfigError{
			Reason: string(gwv1.GatewayReasonRefNotPermitted),
			Message: fmt.Sprintf(
				"clientCertificateRef %v/%v not accessible to a Gateway in namespace %q (missing a ReferenceGrant?)",
				backendTLS.ClientCertificateRef.Name, tlsRes.Source.Namespace, namespace,
			),
		}
	}
	return nil
}

func buildCaCertificateReference(
	ctx krt.HandlerContext,
	ref gwv1.ObjectReference,
	gw controllers.Object,
	configMaps krt.Collection[*corev1.ConfigMap],
	clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle],
	secrets krt.Collection[*corev1.Secret],
) (*SecretReference, *ConfigError) {
	namespace := ptr.OrDefault((*string)(ref.Namespace), gw.GetNamespace())
	name := string(ref.Name)
	res := SecretReference{
		Source: types.NamespacedName{
			Namespace: namespace,
			Name:      name,
		},
		Info: TLSInfo{},
	}

	switch NormalizeReference(&ref.Group, &ref.Kind, schema.GroupKind{}) {
	case wellknown.ConfigMapGVK.GroupKind():
		res.Kind = wellknown.ConfigMapGVK.Kind
		cm := ptr.Flatten(krt.FetchOne(ctx, configMaps, krt.FilterObjectName(res.Source)))
		if cm == nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference, configmap %v not found", res.Source),
			}
		}
		certInfo, err := ExtractRootFromString(cm.Data)
		if err != nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference %v, %v", plainObjectReferenceString(ref), err),
			}
		}
		res.Info.CaCert = certInfo.Cert
	case wellknown.SecretGVK.GroupKind():
		res.Kind = wellknown.SecretGVK.Kind
		scrt := ptr.Flatten(krt.FetchOne(ctx, secrets, krt.FilterObjectName(res.Source)))
		if scrt == nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference, secret %v not found", res.Source),
			}
		}
		certInfo, err := ExtractRoot(scrt.Data)
		if err != nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference %v, %v", plainObjectReferenceString(ref), err),
			}
		}
		res.Info.CaCert = certInfo.Cert
	case wellknown.ClusterTrustBundleGVK.GroupKind():
		if clusterTrustBundles == nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCAKind,
				Message: fmt.Sprintf("invalid CA certificate reference %v, the cluster does not serve the ClusterTrustBundle API", plainObjectReferenceString(ref)),
			}
		}
		// ClusterTrustBundles are cluster scoped; keep the Gateway namespace so no ReferenceGrant is required.
		res.Kind = wellknown.ClusterTrustBundleGVK.Kind
		res.Source.Namespace = gw.GetNamespace()
		bundle := ptr.Flatten(krt.FetchOne(ctx, clusterTrustBundles, krt.FilterKey(name)))
		if bundle == nil {
			return nil, &ConfigError{
				Reason:  InvalidTLSCA,
				Message: fmt.Sprintf("invalid CA certificate reference, clustertrustbundle %v not found", name),
			}
		}
		res.Info.CaCert = []byte(bundle.Spec.TrustBundle)
	default:
		return nil, &ConfigError{
			Reason:  InvalidTLSCAKind,
			Message: fmt.Sprintf("invalid CA certificate reference %v, only secret, configmap, and clustertrustbundle are allowed", plainObjectReferenceString(ref)),
		}
	}

	return &res, nil
}

type SecretReference struct {
	Source types.NamespacedName
	Kind   string
	Info   TLSInfo
}

func buildSecretReference(
	ctx krt.HandlerContext,
	ref gwv1.SecretObjectReference,
	gw controllers.Object,
	secrets krt.Collection[*corev1.Secret],
) (*SecretReference, *ConfigError) {
	if NormalizeReference(ref.Group, ref.Kind, wellknown.SecretGVK.GroupKind()) != wellknown.SecretGVK.GroupKind() {
		return nil, &ConfigError{Reason: InvalidTLS, Message: fmt.Sprintf("invalid certificate reference %v, only secret is allowed", objectReferenceString(ref))}
	}

	secret := types.NamespacedName{
		Name:      string(ref.Name),
		Namespace: ptr.OrDefault((*string)(ref.Namespace), gw.GetNamespace()),
	}

	scrt := ptr.Flatten(krt.FetchOne(ctx, secrets, krt.FilterObjectName(secret)))
	if scrt == nil {
		return nil, &ConfigError{
			Reason:  InvalidTLS,
			Message: fmt.Sprintf("invalid certificate reference %v, secret not found", objectReferenceString(ref)),
		}
	}
	certInfo, err := ExtractCertInfo(scrt)
	if err != nil {
		return nil, &ConfigError{
			Reason:  InvalidTLS,
			Message: fmt.Sprintf("invalid certificate reference %v, %v", objectReferenceString(ref), err),
		}
	}
	res := SecretReference{
		Source: secret,
		Kind:   wellknown.SecretGVK.Kind,
		Info: TLSInfo{
			Cert: certInfo.Cert,
			Key:  certInfo.Key},
	}
	return &res, nil
}

func plainObjectReferenceString(ref gwv1.ObjectReference) string {
	return fmt.Sprintf("%s/%s/%s.%s", ref.Group, ref.Kind, ref.Name, ptr.OrEmpty(ref.Namespace))
}

func objectReferenceString(ref gwv1.SecretObjectReference) string {
	return fmt.Sprintf("%s/%s/%s.%s",
		ptr.OrEmpty(ref.Group),
		ptr.OrEmpty(ref.Kind),
		ref.Name,
		ptr.OrEmpty(ref.Namespace))
}

// ParentRefString returns a string representation of a ParentRef.
func ParentRefString(ref gwv1.ParentReference) string {
	return fmt.Sprintf("%s/%s/%s/%s/%d.%s",
		ptr.OrEmpty(ref.Group),
		ptr.OrEmpty(ref.Kind),
		ref.Name,
		ptr.OrEmpty(ref.SectionName),
		ptr.OrEmpty(ref.Port),
		ptr.OrEmpty(ref.Namespace))
}

// buildHostnameMatch generates a Gateway.spec.servers.hosts section from a listener
func buildHostnameMatch(ctx krt.HandlerContext, localNamespace string, namespaces krt.Collection[*corev1.Namespace], l gwv1.Listener) []string {
	// We may allow all hostnames or a specific one
	hostname := "*"
	if l.Hostname != nil {
		hostname = string(*l.Hostname)
	}

	resp := []string{}
	for _, ns := range namespacesFromSelector(ctx, localNamespace, namespaces, l.AllowedRoutes) {
		// This check is necessary to prevent adding a hostname with an invalid empty namespace
		if len(ns) > 0 {
			resp = append(resp, fmt.Sprintf("%s/%s", ns, hostname))
		}
	}

	// If nothing matched use ~ namespace (match nothing). We need this since its illegal to have an
	// empty hostname list, but we still need the Gateway provisioned to ensure status is properly set and
	// SNI matches are established; we just don't want to actually match any routing rules (yet).
	if len(resp) == 0 {
		return []string{"~/" + hostname}
	}
	return resp
}

// namespacesFromSelector determines a list of allowed namespaces for a given AllowedRoutes
func namespacesFromSelector(ctx krt.HandlerContext, localNamespace string, namespaceCol krt.Collection[*corev1.Namespace], lr *gwv1.AllowedRoutes) []string {
	// Default is to allow only the same namespace
	if lr == nil || lr.Namespaces == nil || lr.Namespaces.From == nil || *lr.Namespaces.From == gwv1.NamespacesFromSame {
		return []string{localNamespace}
	}
	if *lr.Namespaces.From == gwv1.NamespacesFromAll {
		return []string{"*"}
	}

	if lr.Namespaces.Selector == nil {
		// Should never happen, invalid config
		return []string{"*"}
	}

	// gateway-api has selectors, but Istio Gateway just has a list of names. We will run the selector
	// against all namespaces and get a list of matching namespaces that can be converted into a list
	// Istio can handle.
	ls, err := metav1.LabelSelectorAsSelector(lr.Namespaces.Selector)
	if err != nil {
		return nil
	}
	namespaces := []string{}
	namespaceObjects := krt.Fetch(ctx, namespaceCol)
	for _, ns := range namespaceObjects {
		if ls.Matches(toNamespaceSet(ns.Name, ns.Labels)) {
			namespaces = append(namespaces, ns.Name)
		}
	}
	// Ensure stable order
	slices.Sort(namespaces)
	return namespaces
}

// NamespaceNameLabel represents that label added automatically to namespaces is newer Kubernetes clusters
const NamespaceNameLabel = "kubernetes.io/metadata.name"

// toNamespaceSet converts a set of namespace labels to a Set that can be used to select against.
func toNamespaceSet(name string, labels map[string]string) klabels.Set {
	// If namespace label is not set, implicitly insert it to support older Kubernetes versions
	if labels[NamespaceNameLabel] == name {
		// Already set, avoid copies
		return labels
	}
	// First we need a copy to not modify the underlying object
	ret := make(map[string]string, len(labels)+1)
	maps.Copy(ret, labels)
	ret[NamespaceNameLabel] = name
	return ret
}

func GetCommonRouteInfo(spec any) ([]gwv1.ParentReference, []gwv1.Hostname, schema.GroupVersionKind) {
	switch t := spec.(type) {
	case *gwv1.TCPRoute:
		return t.Spec.ParentRefs, nil, wellknown.TCPRouteGVK
	case *gwv1.UDPRoute:
		return t.Spec.ParentRefs, nil, wellknown.UDPRouteGVK
	case *gwv1.TLSRoute:
		return t.Spec.ParentRefs, t.Spec.Hostnames, wellknown.TLSRouteGVK
	case *gwv1.HTTPRoute:
		return t.Spec.ParentRefs, t.Spec.Hostnames, wellknown.HTTPRouteGVK
	case *gwv1b1.HTTPRoute:
		return t.Spec.ParentRefs, t.Spec.Hostnames, wellknown.HTTPRouteGVK
	case *gwv1.GRPCRoute:
		return t.Spec.ParentRefs, t.Spec.Hostnames, wellknown.GRPCRouteGVK
	case *agentgateway.AgentgatewayModel:
		return t.Spec.ParentRefs, nil, modelGVK(t)
	default:
		log.Fatalf("unknown type %T", t)
		return nil, nil, schema.GroupVersionKind{}
	}
}

func defaultString[T ~string](s *T, def string) string {
	if s == nil {
		return def
	}
	return string(*s)
}

func toRouteKind(g schema.GroupVersionKind) gwv1.RouteGroupKind {
	return gwv1.RouteGroupKind{Group: (*gwv1.Group)(&g.Group), Kind: gwv1.Kind(g.Kind)}
}

// createAgwExtensionRefFilter creates Agw filter from Gateway API ExtensionRef filter
func createAgwExtensionRefFilter(
	extensionRef *gwv1.LocalObjectReference,
) *reporter.RouteCondition {
	if extensionRef == nil {
		return nil
	}

	// TODO: support other types of extension refs (TrafficPolicySpec, etc.) https://github.com/kgateway-dev/kgateway/issues/12037

	// Unsupported ExtensionRef
	return &reporter.RouteCondition{
		Type:    gwv1.RouteConditionAccepted,
		Status:  metav1.ConditionFalse,
		Reason:  gwv1.RouteReasonIncompatibleFilters,
		Message: fmt.Sprintf("unsupported ExtensionRef: %s/%s", extensionRef.Group, extensionRef.Kind),
	}
}

func routeGroupKindEqual(rgk1, rgk2 gwv1.RouteGroupKind) bool {
	return rgk1.Kind == rgk2.Kind && getGroup(rgk1) == getGroup(rgk2)
}

func getGroup(rgk gwv1.RouteGroupKind) gwv1.Group {
	return ptr.OrDefault(rgk.Group, wellknown.GatewayGroup)
}

// We can use istio's once they bump to v1 GW API
func GvkFromObject(obj any) schema.GroupVersionKind {
	switch obj.(type) {
	case *gwv1.Gateway:
		return wellknown.GatewayGVK
	case *gwv1.ListenerSet:
		return wellknown.ListenerSetGVK
	default:
		panic("Uknown GVK")
	}
}

const (
	// The ID/name for the certificate chain in kubernetes tls secret.
	TLSSecretCert = "tls.crt"
	// The ID/name for the k8sKey in kubernetes tls secret.
	TLSSecretKey = "tls.key"
	// The ID/name for the CA certificate in kubernetes tls secret
	TLSSecretCaCert = "ca.crt"
)

// ExtractRootFromString extracts the root certificate
func ExtractRootFromString(data map[string]string) (certInfo *CertInfo, err error) {
	conv := make(map[string][]byte, len(data))
	for k, v := range data {
		conv[k] = []byte(v)
	}
	return ExtractRoot(conv)
}

// ExtractRoot extracts the root certificate
func ExtractRoot(data map[string][]byte) (certInfo *CertInfo, err error) {
	ret := &CertInfo{}
	if hasValue(data, TLSSecretCaCert) {
		ret.Cert = data[TLSSecretCaCert]
		return ret, nil
	}
	// No cert found. Try to generate a helpful error message
	if hasKeys(data, TLSSecretCaCert) {
		return nil, fmt.Errorf("found key %q, but it was empty", TLSSecretCaCert)
	}
	found := truncatedKeysMessage(data)
	return nil, fmt.Errorf("found secret, but didn't have expected keys %s; found: %s",
		TLSSecretCaCert, found)
}

// CertInfo wraps a certificate, key, and oscp staple information.
type CertInfo struct {
	// The certificate chain
	Cert []byte
	// The private key
	Key []byte
}

func hasKeys(d map[string][]byte, keys ...string) bool {
	for _, k := range keys {
		_, f := d[k]
		if !f {
			return false
		}
	}
	return true
}

func hasValue(d map[string][]byte, keys ...string) bool {
	for _, k := range keys {
		v := d[k]
		if len(v) == 0 {
			return false
		}
	}
	return true
}

func truncatedKeysMessage(data map[string][]byte) string {
	keys := []string{}
	for k := range data {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	if len(keys) < 3 {
		return strings.Join(keys, ", ")
	}
	return fmt.Sprintf("%s, and %d more...", strings.Join(keys[:3], ", "), len(keys)-3)
}

// ExtractCertInfo extracts server key, certificate, and OCSP staple
func ExtractCertInfo(scrt *corev1.Secret) (certInfo *CertInfo, err error) {
	ret := &CertInfo{}
	if hasValue(scrt.Data, TLSSecretCert, TLSSecretKey) {
		ret.Cert = scrt.Data[TLSSecretCert]
		ret.Key = scrt.Data[TLSSecretKey]
		return ret, nil
	}
	// No cert found. Try to generate a helpful error message
	if hasKeys(scrt.Data, TLSSecretCert, TLSSecretKey) {
		return nil, fmt.Errorf("found keys %q and %q, but they were empty", TLSSecretCert, TLSSecretKey)
	}
	found := truncatedKeysMessage(scrt.Data)
	return nil, fmt.Errorf("found secret, but didn't have expected keys (%s and %s); found: %s",
		TLSSecretCert, TLSSecretKey, found)
}
