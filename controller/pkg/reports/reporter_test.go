package reports_test

import (
	"context"
	"testing"

	"istio.io/istio/pkg/test/util/assert"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/utils/ptr"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/reporter"
	"github.com/agentgateway/agentgateway/controller/pkg/reports"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

const fakeCondition = "agentgateway.dev/SomeCondition"

var ctx = context.Background()

func TestBuildGatewayStatus(t *testing.T) {
	t.Run("recompute insecure frontend validation condition", func(t *testing.T) {
		for _, tt := range []struct {
			name        string
			tls         *gwv1.GatewayTLSConfig
			wantPresent bool
		}{
			{
				name: "fallback disabled",
				tls: &gwv1.GatewayTLSConfig{Frontend: &gwv1.FrontendTLSConfig{
					Default: gwv1.TLSConfig{Validation: &gwv1.FrontendTLSValidation{Mode: gwv1.AllowValidOnly}},
				}},
			},
			{
				name: "per port fallback enabled",
				tls: &gwv1.GatewayTLSConfig{Frontend: &gwv1.FrontendTLSConfig{
					Default: gwv1.TLSConfig{Validation: &gwv1.FrontendTLSValidation{Mode: gwv1.AllowValidOnly}},
					PerPort: []gwv1.TLSPortConfig{{
						Port: 443,
						TLS:  gwv1.TLSConfig{Validation: &gwv1.FrontendTLSValidation{Mode: gwv1.AllowInsecureFallback}},
					}},
				}},
				wantPresent: true,
			},
		} {
			t.Run(tt.name, func(t *testing.T) {
				gw := gw()
				gw.Generation = 2
				gw.Spec.TLS = tt.tls
				gw.Status.Conditions = []metav1.Condition{{
					Type:               string(gwv1.GatewayConditionInsecureFrontendValidationMode),
					Status:             metav1.ConditionTrue,
					ObservedGeneration: 1,
				}}
				rm := reports.NewReportMap()
				reports.NewReporter(&rm).Gateway(gw)
				status := rm.BuildGWStatus(ctx, *gw, 0)
				condition := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionInsecureFrontendValidationMode))
				if (condition != nil) != tt.wantPresent {
					t.Fatalf("InsecureFrontendValidationMode = %v, want present: %v", condition, tt.wantPresent)
				}
				if tt.wantPresent {
					assert.Equal(t, metav1.ConditionTrue, condition.Status)
					assert.Equal(t, int64(2), condition.ObservedGeneration)
				}
			})
		}
	})

	t.Run("build all positive conditions with an empty report", func(t *testing.T) {
		gw := gw()
		rm := reports.NewReportMap()

		r := reports.NewReporter(&rm)
		// Initialize GatewayReporter to mimic translation loop.
		r.Gateway(gw)

		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 2, len(status.Conditions))
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))
	})

	t.Run("preserve conditions set externally", func(t *testing.T) {
		gw := gw()
		gw.Status.Conditions = append(gw.Status.Conditions, metav1.Condition{
			Type:   "gateway.agentgateway.dev/SomeCondition",
			Status: metav1.ConditionFalse,
		})
		rm := reports.NewReportMap()

		r := reports.NewReporter(&rm)
		// Initialize GatewayReporter to mimic translation loop.
		r.Gateway(gw)

		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 3, len(status.Conditions)) // 2 from report, 1 from original status.
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))
	})

	t.Run("preserve invalid parameters over accepted report condition", func(t *testing.T) {
		gw := gw()
		gw.Status.Conditions = append(gw.Status.Conditions, metav1.Condition{
			Type:    string(gwv1.GatewayConditionAccepted),
			Status:  metav1.ConditionFalse,
			Reason:  string(gwv1.GatewayReasonInvalidParameters),
			Message: "bad params",
		})
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).SetCondition(reporter.GatewayCondition{
			Type:    gwv1.GatewayConditionAccepted,
			Status:  metav1.ConditionTrue,
			Reason:  gwv1.GatewayReasonAccepted,
			Message: reports.GatewayAcceptedMessage,
		})

		status := rm.BuildGWStatus(context.Background(), *gw, 0)
		accepted := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionAccepted))

		assert.Equal(t, true, accepted != nil)
		assert.Equal(t, metav1.ConditionFalse, accepted.Status)
		assert.Equal(t, string(gwv1.GatewayReasonInvalidParameters), accepted.Reason)
		assert.Equal(t, "bad params", accepted.Message)

		programmed := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionProgrammed))
		assert.Equal(t, true, programmed != nil)
		assert.Equal(t, metav1.ConditionFalse, programmed.Status)
		assert.Equal(t, string(gwv1.GatewayReasonInvalid), programmed.Reason)
		assert.Equal(t, "bad params", programmed.Message)
	})

	t.Run("preserve specific programmed condition with invalid parameters", func(t *testing.T) {
		gw := gw()
		gw.Status.Conditions = append(gw.Status.Conditions, metav1.Condition{
			Type:    string(gwv1.GatewayConditionAccepted),
			Status:  metav1.ConditionFalse,
			Reason:  string(gwv1.GatewayReasonInvalidParameters),
			Message: "bad params",
		})
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).SetCondition(reporter.GatewayCondition{
			Type:   gwv1.GatewayConditionProgrammed,
			Status: metav1.ConditionFalse,
			Reason: gwv1.GatewayReasonAddressNotUsable,
		})

		status := rm.BuildGWStatus(context.Background(), *gw, 0)
		programmed := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionProgrammed))

		assert.Equal(t, true, programmed != nil)
		assert.Equal(t, metav1.ConditionFalse, programmed.Status)
		assert.Equal(t, string(gwv1.GatewayReasonAddressNotUsable), programmed.Reason)
	})

	t.Run("set negative gateway conditions from report and not add extra conditions", func(t *testing.T) {
		gw := gw()
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).SetCondition(reporter.GatewayCondition{
			Type:   gwv1.GatewayConditionProgrammed,
			Status: metav1.ConditionFalse,
			Reason: gwv1.GatewayReasonAddressNotUsable,
		})
		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 2, len(status.Conditions))
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))

		programmed := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionProgrammed))
		assert.Equal(t, true, programmed != nil)
		assert.Equal(t, metav1.ConditionFalse, programmed.Status)
	})

	t.Run("remove stale invalid condition", func(t *testing.T) {
		gw := gw()
		gw.Generation = 2
		gw.Status.Conditions = append(gw.Status.Conditions, metav1.Condition{
			Type:               string(gwv1.GatewayConditionAccepted),
			Status:             metav1.ConditionFalse,
			ObservedGeneration: 1,
			Reason:             string(gwv1.GatewayReasonInvalidParameters),
			Message:            "bad params",
		})
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).SetCondition(reporter.GatewayCondition{
			Type:    gwv1.GatewayConditionAccepted,
			Status:  metav1.ConditionTrue,
			Reason:  gwv1.GatewayReasonAccepted,
			Message: reports.GatewayAcceptedMessage,
		})
		status := rm.BuildGWStatus(context.Background(), *gw, 0)
		accepted := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionAccepted))

		assert.Equal(t, true, status != nil)
		assert.Equal(t, true, accepted != nil)
		assert.Equal(t, metav1.ConditionTrue, accepted.Status)
		assert.Equal(t, int64(2), accepted.ObservedGeneration)
		assert.Equal(t, string(gwv1.GatewayReasonAccepted), accepted.Reason)
		assert.Equal(t, reports.GatewayAcceptedMessage, accepted.Message)

		programmed := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionProgrammed))
		assert.Equal(t, true, programmed != nil)
		assert.Equal(t, metav1.ConditionTrue, programmed.Status)
		assert.Equal(t, int64(2), programmed.ObservedGeneration)
		assert.Equal(t, string(gwv1.GatewayReasonProgrammed), programmed.Reason)
	})

	t.Run("accepted false can default programmed true", func(t *testing.T) {
		gw := gw()
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).SetCondition(reporter.GatewayCondition{
			Type:    gwv1.GatewayConditionAccepted,
			Status:  metav1.ConditionFalse,
			Reason:  gwv1.GatewayReasonInvalid,
			Message: "partially valid",
		})
		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		programmed := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionProgrammed))
		assert.Equal(t, true, programmed != nil)
		assert.Equal(t, metav1.ConditionTrue, programmed.Status)
		assert.Equal(t, string(gwv1.GatewayReasonProgrammed), programmed.Reason)
		assert.Equal(t, reports.GatewayProgrammedMessage, programmed.Message)
	})

	t.Run("set negative listener conditions from report and not add extra conditions", func(t *testing.T) {
		gw := gw()
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)
		r.Gateway(gw).Listener(listener()).SetCondition(reporter.ListenerCondition{
			Type:   gwv1.ListenerConditionResolvedRefs,
			Status: metav1.ConditionFalse,
			Reason: gwv1.ListenerReasonInvalidRouteKinds,
		})
		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 2, len(status.Conditions))
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))

		resolvedRefs := meta.FindStatusCondition(status.Listeners[0].Conditions, string(gwv1.ListenerConditionResolvedRefs))
		assert.Equal(t, true, resolvedRefs != nil)
		assert.Equal(t, metav1.ConditionFalse, resolvedRefs.Status)
	})

	t.Run("does not modify LastTransitionTime for existing conditions that have not changed", func(t *testing.T) {
		gw := gw()
		rm := reports.NewReportMap()

		r := reports.NewReporter(&rm)
		// Initialize GatewayReporter to mimic translation loop.
		r.Gateway(gw)

		status := rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 2, len(status.Conditions))
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))

		acceptedCond := meta.FindStatusCondition(status.Listeners[0].Conditions, string(gwv1.ListenerConditionAccepted))
		assert.Equal(t, true, acceptedCond != nil)
		oldTransitionTime := acceptedCond.LastTransitionTime

		gw.Status = *status
		status = rm.BuildGWStatus(context.Background(), *gw, 0)

		assert.Equal(t, true, status != nil)
		assert.Equal(t, 2, len(status.Conditions))
		assert.Equal(t, 1, len(status.Listeners))
		assert.Equal(t, 4, len(status.Listeners[0].Conditions))

		acceptedCond = meta.FindStatusCondition(status.Listeners[0].Conditions, string(gwv1.ListenerConditionAccepted))
		assert.Equal(t, true, acceptedCond != nil)
		newTransitionTime := acceptedCond.LastTransitionTime
		assert.Equal(t, oldTransitionTime, newTransitionTime)
	})
}

func TestBuildGatewayStatusListenerMessages(t *testing.T) {
	for _, tc := range []struct {
		name, acceptedMessage, programmedMessage string
		listenerNames                            []gwv1.SectionName
		want                                     string
	}{
		{
			name: "deduplicate identical condition messages", listenerNames: []gwv1.SectionName{"http"},
			acceptedMessage: "conflict", programmedMessage: "conflict",
			want: "Some listeners are not accepted: http: conflict",
		},
		{
			name: "preserve distinct condition messages", listenerNames: []gwv1.SectionName{"http"},
			acceptedMessage: "not accepted", programmedMessage: "not programmed",
			want: "Some listeners are not accepted: http: not accepted; http: not programmed",
		},
		{
			name: "preserve identical messages from different listeners", listenerNames: []gwv1.SectionName{"first", "second"},
			acceptedMessage: "conflict", programmedMessage: "conflict",
			want: "Some listeners are not accepted: first: conflict; second: conflict",
		},
		{
			name: "preserve listener name fallback", listenerNames: []gwv1.SectionName{"http"},
			want: "Some listeners are not accepted: http",
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			gw := gw()
			gw.Spec.Listeners = nil
			for _, name := range tc.listenerNames {
				gw.Spec.Listeners = append(gw.Spec.Listeners, gwv1.Listener{Name: name})
			}
			rm := reports.NewReportMap()
			gwReporter := reports.NewReporter(&rm).Gateway(gw)
			for i := range gw.Spec.Listeners {
				lr := gwReporter.Listener(&gw.Spec.Listeners[i])
				lr.SetCondition(reporter.ListenerCondition{
					Type: gwv1.ListenerConditionAccepted, Status: metav1.ConditionFalse,
					Reason: gwv1.ListenerReasonHostnameConflict, Message: tc.acceptedMessage,
				})
				lr.SetCondition(reporter.ListenerCondition{
					Type: gwv1.ListenerConditionProgrammed, Status: metav1.ConditionFalse,
					Reason: gwv1.ListenerReasonHostnameConflict, Message: tc.programmedMessage,
				})
			}
			status := rm.BuildGWStatus(context.Background(), *gw, 0)
			accepted := meta.FindStatusCondition(status.Conditions, string(gwv1.GatewayConditionAccepted))
			assert.Equal(t, true, accepted != nil)
			assert.Equal(t, metav1.ConditionFalse, accepted.Status)
			assert.Equal(t, string(gwv1.GatewayReasonListenersNotValid), accepted.Reason)
			assert.Equal(t, tc.want, accepted.Message)
			for _, listener := range status.Listeners {
				for _, condition := range listener.Conditions {
					switch condition.Type {
					case string(gwv1.ListenerConditionAccepted):
						assert.Equal(t, tc.acceptedMessage, condition.Message)
					case string(gwv1.ListenerConditionProgrammed):
						assert.Equal(t, tc.programmedMessage, condition.Message)
					}
				}
			}
		})
	}
}

func TestBuildRouteStatus(t *testing.T) {
	t.Run("build all positive route conditions with an empty report", func(t *testing.T) {
		tests := []struct {
			name string
			obj  common.KubeObject
		}{
			{name: "regular httproute", obj: httpRoute()},
			{name: "regular tcproute", obj: tcpRoute()},
			{name: "regular tlsroute", obj: tlsRoute()},
			{name: "regular grpcroute", obj: grpcRoute()},
			{name: "delegatee route", obj: delegateeRoute()},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				rm := reports.NewReportMap()

				r := reports.NewReporter(&rm)
				fakeTranslate(r, tt.obj)
				status := rm.BuildRouteStatus(ctx, tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 2, len(status.Parents[0].Conditions))
			})
		}
	})

	t.Run("preserve conditions set externally", func(t *testing.T) {
		tests := []struct {
			name string
			obj  common.KubeObject
		}{
			{name: "regular httproute", obj: httpRoute(metav1.Condition{Type: fakeCondition})},
			{name: "regular tcproute", obj: tcpRoute(metav1.Condition{Type: fakeCondition})},
			{name: "regular tlsroute", obj: tlsRoute(metav1.Condition{Type: fakeCondition})},
			{name: "regular grpcroute", obj: grpcRoute(metav1.Condition{Type: fakeCondition})},
			{name: "delegatee route", obj: delegateeRoute(metav1.Condition{Type: fakeCondition})},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				rm := reports.NewReportMap()

				r := reports.NewReporter(&rm)
				fakeTranslate(r, tt.obj)
				status := rm.BuildRouteStatus(ctx, tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 3, len(status.Parents[0].Conditions)) // 2 from report, 1 original.
			})
		}
	})

	t.Run("do not report for parentRefs that belong to other controllers", func(t *testing.T) {
		rm := reports.NewReportMap()
		r := reports.NewReporter(&rm)

		route := &gwv1.HTTPRoute{
			Name:      "route",
			Namespace: "default",
			Spec: gwv1.HTTPRouteSpec{
				CommonRouteSpec: gwv1.CommonRouteSpec{
					ParentRefs: []gwv1.ParentReference{
						*parentRef(),
						*otherParentRef(),
					},
				},
			},
			Status: gwv1.HTTPRouteStatus{
				RouteStatus: gwv1.RouteStatus{
					Parents: []gwv1.RouteParentStatus{
						{
							ControllerName: "other.io/controller",
							ParentRef:      *otherParentRef(),
							Conditions: []metav1.Condition{
								{
									Type:   string(gwv1.RouteConditionAccepted),
									Status: metav1.ConditionTrue,
									Reason: string(gwv1.RouteConditionAccepted),
								},
							},
						},
					},
				},
			},
		}

		// Only translate our parentRef.
		r.Route(route).ParentRef(parentRef())

		status := rm.BuildRouteStatus(ctx, route, wellknown.DefaultAgwControllerName)

		assert.Equal(t, true, status != nil)
		// 1 parent is ours, 1 parent is other. The other controller's entry keeps its position and ours is appended.
		assert.Equal(t, 2, len(status.Parents))
		assert.Equal(t, gwv1.GatewayController("other.io/controller"), status.Parents[0].ControllerName)
		assert.Equal(t, 1, len(status.Parents[0].Conditions))
		assert.Equal(t, gwv1.GatewayController(wellknown.DefaultAgwControllerName), status.Parents[1].ControllerName)
		assert.Equal(t, 2, len(status.Parents[1].Conditions))
	})

	t.Run("set negative route conditions from report and not add extra conditions", func(t *testing.T) {
		tests := []struct {
			name      string
			obj       common.KubeObject
			parentRef *gwv1.ParentReference
		}{
			{name: "regular httproute", obj: httpRoute(), parentRef: parentRef()},
			{name: "regular tcproute", obj: tcpRoute(), parentRef: parentRef()},
			{name: "regular tlsroute", obj: tlsRoute(), parentRef: parentRef()},
			{name: "regular grpcroute", obj: grpcRoute(), parentRef: parentRef()},
			{name: "delegatee route", obj: delegateeRoute(), parentRef: parentRouteRef()},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				rm := reports.NewReportMap()
				r := reports.NewReporter(&rm)
				r.Route(tt.obj).ParentRef(tt.parentRef).SetCondition(reporter.RouteCondition{
					Type:   gwv1.RouteConditionResolvedRefs,
					Status: metav1.ConditionFalse,
					Reason: gwv1.RouteReasonBackendNotFound,
				})

				status := rm.BuildRouteStatus(context.Background(), tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 2, len(status.Parents[0].Conditions))

				resolvedRefs := meta.FindStatusCondition(status.Parents[0].Conditions, string(gwv1.RouteConditionResolvedRefs))
				assert.Equal(t, true, resolvedRefs != nil)
				assert.Equal(t, metav1.ConditionFalse, resolvedRefs.Status)
			})
		}
	})

	t.Run("filter out multiple negative route conditions of the same type from report", func(t *testing.T) {
		tests := []struct {
			name      string
			obj       common.KubeObject
			parentRef *gwv1.ParentReference
		}{
			{name: "regular httproute", obj: httpRoute(), parentRef: parentRef()},
			{name: "regular tcproute", obj: tcpRoute(), parentRef: parentRef()},
			{name: "regular tlsroute", obj: tlsRoute(), parentRef: parentRef()},
			{name: "regular grpcroute", obj: grpcRoute(), parentRef: parentRef()},
			{name: "delegatee route", obj: delegateeRoute(), parentRef: parentRouteRef()},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				rm := reports.NewReportMap()
				r := reports.NewReporter(&rm)
				r.Route(tt.obj).ParentRef(tt.parentRef).SetCondition(reporter.RouteCondition{
					Type:   gwv1.RouteConditionResolvedRefs,
					Status: metav1.ConditionFalse,
					Reason: gwv1.RouteReasonBackendNotFound,
				})
				r.Route(tt.obj).ParentRef(tt.parentRef).SetCondition(reporter.RouteCondition{
					Type:   gwv1.RouteConditionResolvedRefs,
					Status: metav1.ConditionFalse,
					Reason: gwv1.RouteReasonBackendNotFound,
				})

				status := rm.BuildRouteStatus(context.Background(), tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 2, len(status.Parents[0].Conditions))

				resolvedRefs := meta.FindStatusCondition(status.Parents[0].Conditions, string(gwv1.RouteConditionResolvedRefs))
				assert.Equal(t, true, resolvedRefs != nil)
				assert.Equal(t, metav1.ConditionFalse, resolvedRefs.Status)
			})
		}
	})

	t.Run("do not modify LastTransitionTime for existing conditions that have not changed", func(t *testing.T) {
		tests := []struct {
			name string
			obj  common.KubeObject
		}{
			{name: "regular httproute", obj: httpRoute()},
			{name: "regular tcproute", obj: tcpRoute()},
			{name: "regular tlsroute", obj: tlsRoute()},
			{name: "regular grpcroute", obj: grpcRoute()},
			{name: "delegatee route", obj: delegateeRoute()},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				rm := reports.NewReportMap()

				r := reports.NewReporter(&rm)
				fakeTranslate(r, tt.obj)
				status := rm.BuildRouteStatus(context.Background(), tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 2, len(status.Parents[0].Conditions))

				resolvedRefs := meta.FindStatusCondition(status.Parents[0].Conditions, string(gwv1.RouteConditionResolvedRefs))
				assert.Equal(t, true, resolvedRefs != nil)
				oldTransitionTime := resolvedRefs.LastTransitionTime

				switch route := tt.obj.(type) {
				case *gwv1.HTTPRoute:
					route.Status.RouteStatus = *status
				case *gwv1.TCPRoute:
					route.Status.RouteStatus = *status
				case *gwv1.TLSRoute:
					route.Status.RouteStatus = *status
				case *gwv1.GRPCRoute:
					route.Status.RouteStatus = *status
				default:
					t.Fatalf("unsupported route type: %T", tt.obj)
				}

				status = rm.BuildRouteStatus(context.Background(), tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 1, len(status.Parents))
				assert.Equal(t, 2, len(status.Parents[0].Conditions))

				resolvedRefs = meta.FindStatusCondition(status.Parents[0].Conditions, string(gwv1.RouteConditionResolvedRefs))
				assert.Equal(t, true, resolvedRefs != nil)
				newTransitionTime := resolvedRefs.LastTransitionTime
				assert.Equal(t, oldTransitionTime, newTransitionTime)
			})
		}
	})

	t.Run("handle multiple ParentRefs on a route", func(t *testing.T) {
		tests := []struct {
			name string
			obj  common.KubeObject
		}{
			{name: "regular HTTPRoute", obj: httpRoute()},
			{name: "regular TCPRoute", obj: tcpRoute()},
			{name: "regular tlsroute", obj: tlsRoute()},
			{name: "regular grpcroute", obj: grpcRoute()},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				switch route := tt.obj.(type) {
				case *gwv1.HTTPRoute:
					route.Spec.ParentRefs = append(route.Spec.ParentRefs, gwv1.ParentReference{
						Name: "additional-gateway",
					})
				case *gwv1.TCPRoute:
					route.Spec.ParentRefs = append(route.Spec.ParentRefs, gwv1.ParentReference{
						Name: "additional-gateway",
					})
				case *gwv1.TLSRoute:
					route.Spec.ParentRefs = append(route.Spec.ParentRefs, gwv1.ParentReference{
						Name: "additional-gateway",
					})
				case *gwv1.GRPCRoute:
					route.Spec.ParentRefs = append(route.Spec.ParentRefs, gwv1.ParentReference{
						Name: "additional-gateway",
					})
				default:
					t.Fatalf("unsupported route type: %T", tt.obj)
				}

				rm := reports.NewReportMap()
				r := reports.NewReporter(&rm)
				fakeTranslate(r, tt.obj)

				status := rm.BuildRouteStatus(ctx, tt.obj, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status != nil)
				assert.Equal(t, 2, len(status.Parents))
				for _, parent := range status.Parents {
					assert.Equal(t, 2, len(parent.Conditions))
				}
			})
		}
	})

	t.Run("associate multiple routes with shared and separate listeners", func(t *testing.T) {
		tests := []struct {
			name      string
			route1    common.KubeObject
			route2    common.KubeObject
			listener1 gwv1.Listener
			listener2 gwv1.Listener
		}{
			{
				name:      "HTTPRoutes with shared and separate listeners",
				route1:    httpRoute(),
				route2:    httpRoute(),
				listener1: gwv1.Listener{Name: "foo-http", Protocol: gwv1.HTTPProtocolType},
				listener2: gwv1.Listener{Name: "bar-http", Protocol: gwv1.HTTPProtocolType},
			},
			{
				name:      "TCPRoutes with shared and separate listeners",
				route1:    tcpRoute(),
				route2:    tcpRoute(),
				listener1: gwv1.Listener{Name: "foo-tcp", Protocol: gwv1.TCPProtocolType},
				listener2: gwv1.Listener{Name: "bar-tcp", Protocol: gwv1.TCPProtocolType},
			},
			{
				name:      "TLSRoutes with shared and separate listeners",
				route1:    tlsRoute(),
				route2:    tlsRoute(),
				listener1: gwv1.Listener{Name: "foo-tls", Protocol: gwv1.TLSProtocolType},
				listener2: gwv1.Listener{Name: "bar-tls", Protocol: gwv1.TLSProtocolType},
			},
			{
				name:      "GRPCRoutes with shared and separate listeners",
				route1:    grpcRoute(),
				route2:    grpcRoute(),
				listener1: gwv1.Listener{Name: "foo-grpc", Protocol: gwv1.HTTPProtocolType},
				listener2: gwv1.Listener{Name: "bar-grpc", Protocol: gwv1.HTTPProtocolType},
			},
		}

		for _, tt := range tests {
			t.Run(tt.name, func(t *testing.T) {
				gw := gw()
				gw.Spec.Listeners = []gwv1.Listener{tt.listener1, tt.listener2}

				switch r1 := tt.route1.(type) {
				case *gwv1.HTTPRoute:
					r1.Spec.ParentRefs[0].SectionName = new(tt.listener1.Name)
				case *gwv1.TCPRoute:
					r1.Spec.ParentRefs[0].SectionName = new(tt.listener1.Name)
				case *gwv1.TLSRoute:
					r1.Spec.ParentRefs[0].SectionName = new(tt.listener1.Name)
				case *gwv1.GRPCRoute:
					r1.Spec.ParentRefs[0].SectionName = new(tt.listener1.Name)
				}

				switch r2 := tt.route2.(type) {
				case *gwv1.HTTPRoute:
					r2.Spec.ParentRefs[0].SectionName = new(tt.listener2.Name)
				case *gwv1.TCPRoute:
					r2.Spec.ParentRefs[0].SectionName = new(tt.listener2.Name)
				case *gwv1.TLSRoute:
					r2.Spec.ParentRefs[0].SectionName = new(tt.listener2.Name)
				case *gwv1.GRPCRoute:
					r2.Spec.ParentRefs[0].SectionName = new(tt.listener2.Name)
				}

				rm := reports.NewReportMap()
				r := reports.NewReporter(&rm)

				fakeTranslate(r, tt.route1)
				fakeTranslate(r, tt.route2)

				status1 := rm.BuildRouteStatus(ctx, tt.route1, wellknown.DefaultAgwControllerName)
				status2 := rm.BuildRouteStatus(ctx, tt.route2, wellknown.DefaultAgwControllerName)

				assert.Equal(t, true, status1 != nil)
				assert.Equal(t, 2, len(status1.Parents[0].Conditions))
				assert.Equal(t, true, status2 != nil)
				assert.Equal(t, 2, len(status2.Parents[0].Conditions))
			})
		}
	})
}

func TestBuildRouteStatusWithMissingParentReferences(t *testing.T) {
	tests := []struct {
		name  string
		route common.KubeObject
	}{
		{name: "HTTPRoute with missing parent reference", route: httpRoute()},
		{name: "TCPRoute with missing parent reference", route: tcpRoute()},
		{name: "TLSRoute with missing parent reference", route: tlsRoute()},
		{name: "GRPCRoute with missing parent reference", route: grpcRoute()},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			switch r := tt.route.(type) {
			case *gwv1.HTTPRoute:
				r.Spec.ParentRefs = nil
			case *gwv1.TCPRoute:
				r.Spec.ParentRefs = nil
			case *gwv1.TLSRoute:
				r.Spec.ParentRefs = nil
			case *gwv1.GRPCRoute:
				r.Spec.ParentRefs = nil
			}

			rm := reports.NewReportMap()
			r := reports.NewReporter(&rm)

			fakeTranslate(r, tt.route)
			status := rm.BuildRouteStatus(ctx, tt.route, wellknown.DefaultAgwControllerName)

			assert.Equal(t, true, status != nil)
			assert.Equal(t, 0, len(status.Parents))
		})
	}
}

func TestBuildRouteStatusClearsStaleStatusOnEmptyRouteReportEntry(t *testing.T) {
	tests := []struct {
		name  string
		route common.KubeObject
	}{
		{
			name: "HTTPRoute with stale status",
			route: httpRoute(
				metav1.Condition{Type: fakeCondition},
			),
		},
		{
			name: "TCPRoute with stale status",
			route: tcpRoute(
				metav1.Condition{Type: fakeCondition},
			),
		},
		{
			name: "TLSRoute with stale status",
			route: tlsRoute(
				metav1.Condition{Type: fakeCondition},
			),
		},
		{
			name: "GRPCRoute with stale status",
			route: grpcRoute(
				metav1.Condition{Type: fakeCondition},
			),
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			rm := reports.NewReportMap()
			r := reports.NewReporter(&rm)

			// Create empty route entry in report map.
			r.Route(tt.route)

			status := rm.BuildRouteStatus(ctx, tt.route, wellknown.DefaultAgwControllerName)

			assert.Equal(t, true, status != nil)
			assert.Equal(t, 0, len(status.Parents))
		})
	}
}

// fakeTranslate mimics the translation loop and reports for the provided route
// along with all parentRefs defined in the route.
func fakeTranslate(reporter reporter.Reporter, obj common.KubeObject) {
	switch route := obj.(type) {
	case *gwv1.HTTPRoute:
		routeReporter := reporter.Route(route)
		for _, pr := range route.Spec.ParentRefs {
			routeReporter.ParentRef(&pr)
		}
	case *gwv1.TCPRoute:
		routeReporter := reporter.Route(route)
		for _, pr := range route.Spec.ParentRefs {
			routeReporter.ParentRef(&pr)
		}
	case *gwv1.TLSRoute:
		routeReporter := reporter.Route(route)
		for _, pr := range route.Spec.ParentRefs {
			routeReporter.ParentRef(&pr)
		}
	case *gwv1.GRPCRoute:
		routeReporter := reporter.Route(route)
		for _, pr := range route.Spec.ParentRefs {
			routeReporter.ParentRef(&pr)
		}
	}
}

func httpRoute(conditions ...metav1.Condition) common.KubeObject {
	route := &gwv1.HTTPRoute{
		Name:      "route",
		Namespace: "default",
	}
	route.Spec.CommonRouteSpec.ParentRefs = append(route.Spec.CommonRouteSpec.ParentRefs, *parentRef())
	if len(conditions) > 0 {
		route.Status.Parents = append(route.Status.Parents, gwv1.RouteParentStatus{
			ParentRef:      *parentRef(),
			Conditions:     conditions,
			ControllerName: wellknown.DefaultAgwControllerName,
		})
	}
	return route
}

func tcpRoute(conditions ...metav1.Condition) common.KubeObject {
	route := &gwv1.TCPRoute{
		Name:      "route",
		Namespace: "default",
	}
	route.Spec.CommonRouteSpec.ParentRefs = append(route.Spec.CommonRouteSpec.ParentRefs, *parentRef())
	if len(conditions) > 0 {
		route.Status.Parents = append(route.Status.Parents, gwv1.RouteParentStatus{
			ParentRef:      *parentRef(),
			Conditions:     conditions,
			ControllerName: wellknown.DefaultAgwControllerName,
		})
	}
	return route
}

func tlsRoute(conditions ...metav1.Condition) common.KubeObject {
	route := &gwv1.TLSRoute{
		Name:      "route",
		Namespace: "default",
	}
	route.Spec.CommonRouteSpec.ParentRefs = append(route.Spec.CommonRouteSpec.ParentRefs, *parentRef())
	if len(conditions) > 0 {
		route.Status.Parents = append(route.Status.Parents, gwv1.RouteParentStatus{
			ParentRef:      *parentRef(),
			Conditions:     conditions,
			ControllerName: wellknown.DefaultAgwControllerName,
		})
	}
	return route
}

func grpcRoute(conditions ...metav1.Condition) common.KubeObject {
	route := &gwv1.GRPCRoute{
		Name:      "route",
		Namespace: "default",
	}
	route.Spec.CommonRouteSpec.ParentRefs = append(route.Spec.CommonRouteSpec.ParentRefs, *parentRef())
	if len(conditions) > 0 {
		route.Status.Parents = append(route.Status.Parents, gwv1.RouteParentStatus{
			ParentRef:      *parentRef(),
			Conditions:     conditions,
			ControllerName: wellknown.DefaultAgwControllerName,
		})
	}
	return route
}

func parentRef() *gwv1.ParentReference {
	return &gwv1.ParentReference{
		Name: "agentgateway-gtw",
	}
}

func otherParentRef() *gwv1.ParentReference {
	return &gwv1.ParentReference{
		Name: "other-gtw",
	}
}

func delegateeRoute(conditions ...metav1.Condition) common.KubeObject {
	route := &gwv1.HTTPRoute{
		Name:      "child-route",
		Namespace: "default",
	}
	route.Spec.CommonRouteSpec.ParentRefs = append(route.Spec.CommonRouteSpec.ParentRefs, *parentRouteRef())
	if len(conditions) > 0 {
		route.Status.Parents = append(route.Status.Parents, gwv1.RouteParentStatus{
			ParentRef:      *parentRouteRef(),
			Conditions:     conditions,
			ControllerName: wellknown.DefaultAgwControllerName,
		})
	}
	return route
}

func parentRouteRef() *gwv1.ParentReference {
	return &gwv1.ParentReference{
		Group:     ptr.To(gwv1.Group("gateway.networking.k8s.io")),
		Kind:      ptr.To(gwv1.Kind("HTTPRoute")),
		Name:      "parent-route",
		Namespace: ptr.To(gwv1.Namespace("default")),
	}
}

func gw() *gwv1.Gateway {
	g := &gwv1.Gateway{
		Namespace: "default",
		Name:      "agentgateway-gtw",
	}
	g.Spec.Listeners = append(g.Spec.Listeners, *listener())
	return g
}

func listener() *gwv1.Listener {
	return &gwv1.Listener{
		Name: "http",
	}
}
