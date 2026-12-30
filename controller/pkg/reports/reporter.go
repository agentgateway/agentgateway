package reports

import (
	"fmt"
	"log/slog"

	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/pluginsdk/reporter"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

type ReportMap struct {
	Gateways   map[types.NamespacedName]*GatewayReport
	HTTPRoutes map[types.NamespacedName]*RouteReport
	GRPCRoutes map[types.NamespacedName]*RouteReport
	TCPRoutes  map[types.NamespacedName]*RouteReport
	TLSRoutes  map[types.NamespacedName]*RouteReport
	UDPRoutes  map[types.NamespacedName]*RouteReport
	Models     map[types.NamespacedName]*RouteReport
}

type GatewayReport struct {
	conditions         []metav1.Condition
	listeners          map[string]*ListenerReport
	observedGeneration int64
}

type ListenerReport struct {
	Status gwv1.ListenerStatus
}

type RouteReport struct {
	sectionScopedParents bool
	Parents              map[ParentRefKey]*ParentRefReport
	observedGeneration   int64
}

// TODO: rename to e.g. RouteParentRefReport
type ParentRefReport struct {
	Conditions []metav1.Condition
}

type ParentRefKey struct {
	SectionName gwv1.SectionName
	Port        gwv1.PortNumber
	Group       string
	Kind        string
	types.NamespacedName
}

func NewReportMap() ReportMap {
	return ReportMap{
		Gateways:   make(map[types.NamespacedName]*GatewayReport),
		HTTPRoutes: make(map[types.NamespacedName]*RouteReport),
		GRPCRoutes: make(map[types.NamespacedName]*RouteReport),
		TCPRoutes:  make(map[types.NamespacedName]*RouteReport),
		TLSRoutes:  make(map[types.NamespacedName]*RouteReport),
		UDPRoutes:  make(map[types.NamespacedName]*RouteReport),
		Models:     make(map[types.NamespacedName]*RouteReport),
	}
}

func key(obj metav1.Object) types.NamespacedName {
	return types.NamespacedName{Namespace: obj.GetNamespace(), Name: obj.GetName()}
}

// Returns a GatewayReport for the provided Gateway, nil if there is not a report present.
// This is different than the Reporter.Gateway() method, as we need to understand when
// reports are not generated for a Gateway that has been translated.
//
// NOTE: Exported for unit testing, validation_test.go should be refactored to reduce this visibility
func (r *ReportMap) Gateway(gateway *gwv1.Gateway) *GatewayReport {
	key := key(gateway)
	return r.Gateways[key]
}

func (r *ReportMap) newGatewayReport(gateway *gwv1.Gateway) *GatewayReport {
	gr := &GatewayReport{}
	gr.observedGeneration = gateway.Generation
	key := key(gateway)
	r.Gateways[key] = gr
	return gr
}

// route returns a RouteReport for the provided route object, nil if a report is not present.
// This is different than the Reporter.Route() method, as we need to understand when
// reports are not generated for a route that has been translated. Supported object types are:
//
// * HTTPRoute
// * TCPRoute
// * TLSRoute
// * UDPRoute
// * GRPCRoute
// * AgentgatewayModel
func (r *ReportMap) route(obj metav1.Object) *RouteReport {
	key := key(obj)

	switch obj.(type) {
	case *gwv1.HTTPRoute:
		return r.HTTPRoutes[key]
	case *gwv1.TCPRoute:
		return r.TCPRoutes[key]
	case *gwv1.TLSRoute:
		return r.TLSRoutes[key]
	case *gwv1.UDPRoute:
		return r.UDPRoutes[key]
	case *gwv1.GRPCRoute:
		return r.GRPCRoutes[key]
	case *agentgateway.AgentgatewayModel:
		return r.Models[key]
	default:
		slog.Warn("unsupported route type", "route_type", fmt.Sprintf("%T", obj))
		return nil
	}
}

func (r *ReportMap) newRouteReport(obj metav1.Object) *RouteReport {
	rr := &RouteReport{
		observedGeneration: obj.GetGeneration(),
	}

	key := key(obj)

	switch obj.(type) {
	case *gwv1.HTTPRoute:
		r.HTTPRoutes[key] = rr
	case *gwv1.TCPRoute:
		r.TCPRoutes[key] = rr
	case *gwv1.TLSRoute:
		r.TLSRoutes[key] = rr
	case *gwv1.UDPRoute:
		r.UDPRoutes[key] = rr
	case *gwv1.GRPCRoute:
		r.GRPCRoutes[key] = rr
	case *agentgateway.AgentgatewayModel:
		rr.sectionScopedParents = true
		r.Models[key] = rr
	default:
		slog.Warn("unsupported route type", "route_type", fmt.Sprintf("%T", obj))
		return nil
	}

	return rr
}

func (g *GatewayReport) Listener(listener *gwv1.Listener) reporter.ListenerReporter {
	return g.listener(string(listener.Name))
}

func (g *GatewayReport) listener(listenerName string) *ListenerReport {
	if g.listeners == nil {
		g.listeners = make(map[string]*ListenerReport)
	}

	// Return the ListenerReport if it already exists
	if lr, exists := g.listeners[listenerName]; exists {
		return lr
	}

	// Create and add the new ListenerReport if it doesn't exist
	lr := NewListenerReport(listenerName)
	g.listeners[listenerName] = lr
	return lr
}

func (g *GatewayReport) GetConditions() []metav1.Condition {
	if g == nil {
		return []metav1.Condition{}
	}
	return g.conditions
}

func (g *GatewayReport) SetCondition(gc reporter.GatewayCondition) {
	condition := metav1.Condition{
		Type:    string(gc.Type),
		Status:  gc.Status,
		Reason:  string(gc.Reason),
		Message: BoundConditionMessage(gc.Message),
	}
	meta.SetStatusCondition(&g.conditions, condition)
}

func NewListenerReport(name string) *ListenerReport {
	lr := ListenerReport{}
	// Set SupportedKinds to empty slice because it must be non-nil
	// without it, it will fail to set status
	lr.Status.SupportedKinds = []gwv1.RouteGroupKind{}
	lr.Status.Name = gwv1.SectionName(name)
	lr.Status.SupportedKinds = []gwv1.RouteGroupKind{} // Initialize with empty slice
	return &lr
}

func (l *ListenerReport) SetCondition(lc reporter.ListenerCondition) {
	condition := metav1.Condition{
		Type:    string(lc.Type),
		Status:  lc.Status,
		Reason:  string(lc.Reason),
		Message: BoundConditionMessage(lc.Message),
	}
	meta.SetStatusCondition(&l.Status.Conditions, condition)
}

func (l *ListenerReport) SetSupportedKinds(rgks []gwv1.RouteGroupKind) {
	l.Status.SupportedKinds = rgks
}

func (l *ListenerReport) SetAttachedRoutes(n uint) {
	l.Status.AttachedRoutes = int32(n) //nolint:gosec // G115: route count is always non-negative
}

type statusReporter struct {
	report *ReportMap
}

func (r *statusReporter) Gateway(gateway *gwv1.Gateway) reporter.GatewayReporter {
	gr := r.report.Gateway(gateway)
	if gr == nil {
		gr = r.report.newGatewayReport(gateway)
	}
	return gr
}

func (r *statusReporter) Route(obj metav1.Object) reporter.RouteReporter {
	rr := r.report.route(obj)
	if rr == nil {
		rr = r.report.newRouteReport(obj)
	}
	return rr
}

// TODO: flesh out
func (r *RouteReport) getParentRefKey(parentRef *gwv1.ParentReference) ParentRefKey {
	var group string
	if parentRef.Group != nil {
		group = string(*parentRef.Group)
	} else {
		group = canonicalGroup(parentRef.Kind)
	}
	var kind string
	if parentRef.Kind != nil {
		kind = string(*parentRef.Kind)
	}
	var ns string
	if parentRef.Namespace != nil {
		ns = string(*parentRef.Namespace)
	}
	key := ParentRefKey{
		Group:     group,
		Kind:      kind,
		Namespace: ns, Name: string(parentRef.Name),
	}
	// Model parents distinguish individual listener and HTTPRoute rule references.
	// Other route translators still aggregate their reports by parent object.
	if r.sectionScopedParents {
		key.SectionName = ptr.OrEmpty(parentRef.SectionName)
		key.Port = ptr.OrEmpty(parentRef.Port)
	}
	return key
}

func canonicalGroup(kind *gwv1.Kind) string {
	if kind == nil {
		return ""
	}
	return wellknown.KnownGvkByKind[string(*kind)].Group
}

// getParentRefOrNil returns a ParentRefReport for the given parentRef if and only if
// that parentRef exists in the report (i.e. the parentRef was encountered during translation)
// If no report is found, nil is returned, signaling this parentRef is unknown to the report
func (r *RouteReport) getParentRefOrNil(parentRef *gwv1.ParentReference) *ParentRefReport {
	key := r.getParentRefKey(parentRef)
	if r.Parents == nil {
		r.Parents = make(map[ParentRefKey]*ParentRefReport)
	}
	return r.Parents[key]
}

func (r *RouteReport) parentRef(parentRef *gwv1.ParentReference) *ParentRefReport {
	key := r.getParentRefKey(parentRef)
	if r.Parents == nil {
		r.Parents = make(map[ParentRefKey]*ParentRefReport)
	}
	var prr *ParentRefReport
	prr, ok := r.Parents[key]
	if !ok {
		prr = &ParentRefReport{}
		r.Parents[key] = prr
	}
	return prr
}

// parentRefs returns a list of ParentReferences associated with the RouteReport.
// It is used to update the Status of delegatee routes who may not specify
// the parentRefs field.
func (r *RouteReport) parentRefs() []gwv1.ParentReference {
	var refs []gwv1.ParentReference
	for key := range r.Parents {
		var ns *gwv1.Namespace
		if key.Namespace != "" {
			ns = new(gwv1.Namespace(key.Namespace))
		}
		parentRef := gwv1.ParentReference{
			Group:     new(gwv1.Group(key.Group)),
			Kind:      new(gwv1.Kind(key.Kind)),
			Name:      gwv1.ObjectName(key.Name),
			Namespace: ns,
		}
		if key.SectionName != "" {
			parentRef.SectionName = new(key.SectionName)
		}
		if key.Port != 0 {
			parentRef.Port = new(key.Port)
		}
		refs = append(refs, parentRef)
	}
	return refs
}

func (r *RouteReport) ParentRef(parentRef *gwv1.ParentReference) reporter.ParentRefReporter {
	return r.parentRef(parentRef)
}

func (prr *ParentRefReport) SetCondition(rc reporter.RouteCondition) {
	condition := metav1.Condition{
		Type:    string(rc.Type),
		Status:  rc.Status,
		Reason:  string(rc.Reason),
		Message: BoundConditionMessage(rc.Message),
	}
	meta.SetStatusCondition(&prr.Conditions, condition)
}

func NewReporter(reportMap *ReportMap) reporter.Reporter {
	return &statusReporter{
		report: reportMap,
	}
}
