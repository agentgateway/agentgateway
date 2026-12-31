package main

import (
	"bytes"
	"cmp"
	"errors"
	"flag"
	"fmt"
	"go/ast"
	"go/types"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"runtime/debug"
	"slices"
	"strings"

	"golang.org/x/tools/go/packages"
	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"sigs.k8s.io/controller-tools/pkg/crd"
	crdmarkers "sigs.k8s.io/controller-tools/pkg/crd/markers"
	"sigs.k8s.io/controller-tools/pkg/loader"
	"sigs.k8s.io/controller-tools/pkg/markers"
	"sigs.k8s.io/yaml"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
)

const (
	atLeastOneFieldSetMarker  = "kubebuilder:validation:AtLeastOneFieldSet"
	conditionalPolicyMarker   = "kubebuilder:validation:ConditionalPolicy"
	ifThenOnlyFieldsMarker    = "kubebuilder:validation:IfThenOnlyFields"
	overrideXValidationMarker = "kubebuilder:validation:OverrideXValidation"
)

type pathList []string

func (p *pathList) String() string {
	return strings.Join(*p, ",")
}

func (p *pathList) Set(value string) error {
	for part := range strings.SplitSeq(value, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		*p = append(*p, part)
	}
	return nil
}

// +controllertools:marker:generateHelp:category="CRD validation"
type AtLeastOneFieldSet struct {
	Fields  []string `marker:",optional"`
	Exclude []string `marker:",optional"`
	Message string   `marker:",optional"`
}

// +controllertools:marker:generateHelp:category="CRD validation"
type IfThenOnlyFields struct {
	If      string
	Fields  []string
	Message string `marker:",optional"`
}

// +controllertools:marker:generateHelp:category="CRD validation"
type ConditionalPolicy struct {
	Fields  []string `marker:",optional"`
	Message string   `marker:",optional"`
}

// +controllertools:marker:generateHelp:category="CRD validation"
type OverrideXValidation struct {
	MessageContains   string `marker:"messageContains"`
	Rule              string `marker:",optional"`
	Message           string `marker:",optional"`
	MessageExpression string `marker:"messageExpression,optional"`
	Reason            string `marker:"reason,optional"`
	FieldPath         string `marker:"fieldPath,optional"`
	OptionalOldSelf   *bool  `marker:"optionalOldSelf,optional"`
}

func (m AtLeastOneFieldSet) ApplyToSchema(_ *crdmarkers.SchemaContext, schema *apiextensionsv1.JSONSchemaProps) error {
	allFields := sortedPropertyNames(schema)
	if len(m.Fields) > 0 {
		allFields = dedupeAndSort(append(allFields, m.Fields...))
	}
	if len(m.Exclude) > 0 {
		allFields = dedupeAndSort(append(allFields, m.Exclude...))
	}
	return applyAtLeastOneFieldSet(schema, allFields, m)
}

func (AtLeastOneFieldSet) ApplyPriority() crdmarkers.ApplyPriority {
	return crdmarkers.AtLeastOneOf{}.ApplyPriority() + 1
}

func main() {
	var paths pathList
	outputDir := flag.String("output-dir", "", "directory to write CRD YAMLs")
	maxDescLen := flag.Int("max-desc-len", 0, "maximum description length (0 disables descriptions)")
	crdVersion := flag.String("crd-version", apiextensionsv1.SchemeGroupVersion.Version, "CRD API version")
	flag.Var(&paths, "path", "Go package path root to load (repeatable or comma-separated)")
	flag.Parse()

	if *outputDir == "" {
		exitWithErr(fmt.Errorf("--output-dir is required"))
	}
	if len(paths) == 0 {
		exitWithErr(fmt.Errorf("at least one --path is required"))
	}

	if err := os.MkdirAll(*outputDir, 0o755); err != nil {
		exitWithErr(fmt.Errorf("create output dir %q: %w", *outputDir, err))
	}

	if err := generateCRDs(paths, *outputDir, *maxDescLen, *crdVersion); err != nil {
		exitWithErr(err)
	}
}

func exitWithErr(err error) {
	_, _ = fmt.Fprintf(os.Stderr, "custom CRD generation failed: %v\n", err)
	os.Exit(1)
}

func generateCRDs(paths []string, outputDir string, maxDescLen int, crdVersion string) error {
	roots, err := loader.LoadRoots(paths...)
	if err != nil {
		return fmt.Errorf("load roots: %w", err)
	}

	generator := &crd.Generator{}
	parser := &crd.Parser{
		Collector: &markers.Collector{Registry: &markers.Registry{}},
		Checker: &loader.TypeChecker{
			NodeFilters: []loader.NodeFilter{generator.CheckFilter()},
		},
	}

	if err := generator.RegisterMarkers(parser.Collector.Registry); err != nil {
		return fmt.Errorf("register builtin markers: %w", err)
	}
	if err := registerCustomMarkers(parser.Collector.Registry); err != nil {
		return fmt.Errorf("register custom markers: %w", err)
	}

	crd.AddKnownTypes(parser)
	parser.PackageOverrides["k8s.io/apimachinery/pkg/api/resource"] = func(p *crd.Parser, pkg *loader.Package) {
		p.Schemata[crd.TypeIdent{Name: "Quantity", Package: pkg}] = apiextensionsv1.JSONSchemaProps{
			XIntOrString: true,
			AnyOf: []apiextensionsv1.JSONSchemaProps{
				{Type: "integer"},
				{Type: "string"},
			},
			Pattern: agentgateway.QuantityPattern,
		}
	}
	boundIntegers(parser, roots)
	for _, root := range roots {
		parser.NeedPackage(root)
	}

	if err := populateInferredMarkerFields(parser); err != nil {
		return fmt.Errorf("populate inferred marker fields: %w", err)
	}
	metav1Pkg := crd.FindMetav1(roots)
	if metav1Pkg == nil {
		return fmt.Errorf("no objects in roots (nothing imported metav1)")
	}

	kubeKinds := crd.FindKubeKinds(parser, metav1Pkg)
	if len(kubeKinds) == 0 {
		return fmt.Errorf("found zero Kubernetes kinds for paths: %s", strings.Join(paths, ", "))
	}

	// After kind discovery: this indexes imported packages, which would otherwise make FindKubeKinds emit upstream CRDs
	if err := applyImportedDescriptionOverrides(parser, roots); err != nil {
		return fmt.Errorf("apply imported description overrides: %w", err)
	}

	for _, groupKind := range kubeKinds {
		parser.NeedCRDFor(groupKind, &maxDescLen)
		crdRaw := parser.CustomResourceDefinitions[groupKind]
		if err := applyPostSchemaMarkersToCRD(parser, &crdRaw, groupKind); err != nil {
			return fmt.Errorf("apply post-schema markers to CRD %s/%s: %w", groupKind.Group, groupKind.Kind, err)
		}
		addAttribution(&crdRaw)
		crd.FixTopLevelMetadata(crdRaw)

		converted, err := crd.AsVersion(crdRaw, schema.GroupVersion{Group: apiextensionsv1.SchemeGroupVersion.Group, Version: crdVersion})
		if err != nil {
			return fmt.Errorf("convert CRD %s/%s: %w", groupKind.Group, groupKind.Kind, err)
		}

		crdV1, ok := converted.(*apiextensionsv1.CustomResourceDefinition)
		if !ok {
			return fmt.Errorf("unexpected converted type %T", converted)
		}
		fixIntOrStringSchemas(crdV1)
		removeDescriptionFromMetadata(crdV1)

		out, err := marshalCRD(crdV1)
		if err != nil {
			return fmt.Errorf("marshal CRD %s/%s: %w", groupKind.Group, groupKind.Kind, err)
		}

		fileName := fmt.Sprintf("%s_%s.yaml", crdRaw.Spec.Group, crdRaw.Spec.Names.Plural)
		filePath := filepath.Join(outputDir, fileName)
		// nolint:gosec // G306: not relevant here
		if err := os.WriteFile(filePath, out, 0o644); err != nil {
			return fmt.Errorf("write CRD %q: %w", filePath, err)
		}
	}

	if loader.PrintErrors(roots, packages.TypeError) {
		return fmt.Errorf("not all generators ran successfully")
	}

	return nil
}

// boundIntegers wraps the loading of every package reachable from roots so that each unsigned or
// narrow signed integer field and named type gets Minimum/Maximum markers matching the range the
// Go type can decode. Markers written in the source take precedence.
func boundIntegers(parser *crd.Parser, roots []*loader.Package) {
	rootSet := make(map[*loader.Package]bool, len(roots))
	for _, root := range roots {
		rootSet[root] = true
	}
	visited := make(map[string]bool)
	var visit func(pkg *loader.Package)
	visit = func(pkg *loader.Package) {
		path := loader.NonVendorPath(pkg.PkgPath)
		if visited[path] {
			return
		}
		visited[path] = true
		load := parser.PackageOverrides[path]
		parser.PackageOverrides[path] = func(p *crd.Parser, pkg *loader.Package) {
			if load != nil {
				load(p, pkg)
			} else {
				p.AddPackage(pkg)
			}
			addIntegerBounds(p, pkg, rootSet[pkg])
		}
		for _, imported := range pkg.Imports() {
			visit(imported)
		}
	}
	for _, root := range roots {
		visit(root)
	}
}

func addIntegerBounds(parser *crd.Parser, pkg *loader.Package, isRoot bool) {
	pkg.NeedTypesInfo()
	for _, name := range pkg.Types.Scope().Names() {
		info := parser.LookupType(pkg, name)
		if info == nil {
			continue
		}
		// Fields typed with an alias are bounded directly, as derefUnalias resolves the alias.
		if !info.RawSpec.Assign.IsValid() {
			setIntegerBounds(&info.Markers, pkg.TypesInfo.TypeOf(info.RawSpec.Type))
		}
		for i := range info.Fields {
			field := &info.Fields[i]
			typ := derefUnalias(pkg.TypesInfo.TypeOf(field.RawField.Type))
			setIntegerBounds(&field.Markers, typ)
			if isRoot && hasBoundedElement(typ) {
				pkg.AddError(loader.ErrFromNode(fmt.Errorf("%s.%s: integer elements cannot be bounded; use a named integer type for the element", name, field.Name), field.RawField))
			}
		}
	}
}

func derefUnalias(typ types.Type) types.Type {
	typ = types.Unalias(typ)
	if ptr, ok := typ.(*types.Pointer); ok {
		return types.Unalias(ptr.Elem())
	}
	return typ
}

// integerRange returns the range the typed client can decode for an unnamed unsigned or narrow
// signed integer type. A zero maximum means only the minimum is bounded.
func integerRange(typ types.Type) (minimum, maximum float64, ok bool) {
	basic, ok := types.Unalias(typ).(*types.Basic)
	if !ok {
		return 0, 0, false
	}
	switch basic.Kind() {
	case types.Int8:
		return math.MinInt8, math.MaxInt8, true
	case types.Int16:
		return math.MinInt16, math.MaxInt16, true
	case types.Int32:
		// Older API servers do not enforce format: int32.
		return math.MinInt32, math.MaxInt32, true
	case types.Uint8:
		return 0, math.MaxUint8, true
	case types.Uint16:
		return 0, math.MaxUint16, true
	case types.Uint32:
		// controller-tools emits format: int32 for uint32.
		return 0, math.MaxInt32, true
	}
	return 0, 0, basic.Info()&types.IsUnsigned != 0
}

// setIntegerBounds adds bounds when typ is an unnamed unsigned or narrow signed integer type.
// Named types are bounded by their own schema.
func setIntegerBounds(vals *markers.MarkerValues, typ types.Type) {
	minimum, maximum, ok := integerRange(typ)
	if !ok {
		return
	}
	if *vals == nil {
		*vals = markers.MarkerValues{}
	}
	if _, ok := (*vals)["kubebuilder:validation:Minimum"]; !ok {
		(*vals)["kubebuilder:validation:Minimum"] = []any{crdmarkers.Minimum(minimum)}
	}
	if _, ok := (*vals)["kubebuilder:validation:Maximum"]; !ok && maximum != 0 {
		(*vals)["kubebuilder:validation:Maximum"] = []any{crdmarkers.Maximum(maximum)}
	}
}

// hasBoundedElement reports whether a slice, array or map has unnamed elements or keys that need
// integer bounds, which field markers cannot add. []byte is serialized as a base64 string.
func hasBoundedElement(typ types.Type) bool {
	isBounded := func(t types.Type) bool {
		_, _, ok := integerRange(derefUnalias(t))
		return ok
	}
	switch t := typ.(type) {
	case *types.Slice:
		basic, ok := types.Unalias(t.Elem()).(*types.Basic)
		return isBounded(t.Elem()) && !(ok && basic.Kind() == types.Uint8)
	case *types.Array:
		return isBounded(t.Elem())
	case *types.Map:
		return isBounded(t.Key()) || isBounded(t.Elem())
	}
	return false
}

func fixIntOrStringSchemas(crdObj *apiextensionsv1.CustomResourceDefinition) {
	for i := range crdObj.Spec.Versions {
		version := &crdObj.Spec.Versions[i]
		if version.Schema == nil || version.Schema.OpenAPIV3Schema == nil {
			continue
		}
		crd.EditSchema(version.Schema.OpenAPIV3Schema, intOrStringSchemaFixer{})
	}
}

type intOrStringSchemaFixer struct{}

func (intOrStringSchemaFixer) Visit(schema *apiextensionsv1.JSONSchemaProps) crd.SchemaVisitor {
	if schema == nil {
		return nil
	}
	if schema.XIntOrString && schema.Type == "object" {
		schema.Type = ""
		if !hasIntegerAndStringAnyOf(schema.AnyOf) {
			schema.AnyOf = append(schema.AnyOf,
				apiextensionsv1.JSONSchemaProps{Type: "integer"},
				apiextensionsv1.JSONSchemaProps{Type: "string"},
			)
		}
	}
	return intOrStringSchemaFixer{}
}

func hasIntegerAndStringAnyOf(anyOf []apiextensionsv1.JSONSchemaProps) bool {
	hasInteger := false
	hasString := false
	for _, schema := range anyOf {
		switch schema.Type {
		case "integer":
			hasInteger = true
		case "string":
			hasString = true
		}
	}
	return hasInteger && hasString
}

func registerCustomMarkers(registry *markers.Registry) error {
	defs := []*markers.Definition{
		markers.Must(markers.MakeDefinition(atLeastOneFieldSetMarker, markers.DescribesType, AtLeastOneFieldSet{})),
		markers.Must(markers.MakeDefinition(conditionalPolicyMarker, markers.DescribesType, ConditionalPolicy{})),
		markers.Must(markers.MakeDefinition(ifThenOnlyFieldsMarker, markers.DescribesType, IfThenOnlyFields{})),
		markers.Must(markers.MakeDefinition(overrideXValidationMarker, markers.DescribesType, OverrideXValidation{})),
	}
	for _, def := range defs {
		if err := registry.Register(def); err != nil {
			return err
		}
	}
	return nil
}

func populateInferredMarkerFields(parser *crd.Parser) error {
	fieldCache := make(map[crd.TypeIdent][]string)
	inProgress := make(map[crd.TypeIdent]bool)

	candidates, err := inferredMarkerCandidates(parser)
	if err != nil {
		return err
	}

	for _, candidate := range candidates {
		inferredFields, err := allJSONFieldNamesForType(parser, candidate.typ, candidate.info, fieldCache, inProgress)
		if err != nil {
			return fmt.Errorf("%s: %w", candidate.typ, err)
		}

		markerVals := candidate.info.Markers[atLeastOneFieldSetMarker]
		for i, raw := range markerVals {
			marker, err := asAtLeastOneFieldSet(raw)
			if err != nil {
				return fmt.Errorf("%s: %w", candidate.typ, err)
			}
			if len(marker.Fields) == 0 {
				marker.Fields = append([]string(nil), inferredFields...)
				markerVals[i] = marker
			}
		}
	}

	return nil
}

type inferredMarkerCandidate struct {
	typ  crd.TypeIdent
	info *markers.TypeInfo
}

// inferredMarkerCandidates returns types with AtLeastOneFieldSet markers that need field
// inference. Snapshot before inference: walking inline embedded fields can call
// parser.NeedPackage and mutate parser.Types. Late-loaded types must not join this pass by
// map-iteration luck; markers left without inferred fields are resolved later from their
// generated schema node in ApplyToSchema.
func inferredMarkerCandidates(parser *crd.Parser) ([]inferredMarkerCandidate, error) {
	candidates := make([]inferredMarkerCandidate, 0, len(parser.Types))
	for typ, info := range parser.Types {
		needInferredFields := false
		for _, raw := range info.Markers[atLeastOneFieldSetMarker] {
			marker, err := asAtLeastOneFieldSet(raw)
			if err != nil {
				return nil, fmt.Errorf("%s: %w", typ, err)
			}
			if len(marker.Fields) == 0 {
				needInferredFields = true
				break
			}
		}
		if needInferredFields {
			candidates = append(candidates, inferredMarkerCandidate{typ: typ, info: info})
		}
	}

	// Sort so processing order (and which error surfaces first) is deterministic.
	slices.SortFunc(candidates, func(a, b inferredMarkerCandidate) int {
		iPkg := loader.NonVendorPath(a.typ.Package.PkgPath)
		jPkg := loader.NonVendorPath(b.typ.Package.PkgPath)
		if iPkg != jPkg {
			return cmp.Compare(iPkg, jPkg)
		}
		return cmp.Compare(a.typ.Name, b.typ.Name)
	})
	return candidates, nil
}

func asAtLeastOneFieldSet(raw any) (AtLeastOneFieldSet, error) {
	switch marker := raw.(type) {
	case AtLeastOneFieldSet:
		return marker, nil
	case *AtLeastOneFieldSet:
		if marker == nil {
			return AtLeastOneFieldSet{}, fmt.Errorf("unexpected nil marker for %s", atLeastOneFieldSetMarker)
		}
		return *marker, nil
	default:
		return AtLeastOneFieldSet{}, fmt.Errorf("unexpected marker value %T for %s", raw, atLeastOneFieldSetMarker)
	}
}

func asOverrideXValidation(raw any) (OverrideXValidation, error) {
	switch marker := raw.(type) {
	case OverrideXValidation:
		return marker, nil
	case *OverrideXValidation:
		if marker == nil {
			return OverrideXValidation{}, fmt.Errorf("unexpected nil marker for %s", overrideXValidationMarker)
		}
		return *marker, nil
	default:
		return OverrideXValidation{}, fmt.Errorf("unexpected marker value %T for %s", raw, overrideXValidationMarker)
	}
}

func asConditionalPolicy(raw any) (ConditionalPolicy, error) {
	switch marker := raw.(type) {
	case ConditionalPolicy:
		return marker, nil
	case *ConditionalPolicy:
		if marker == nil {
			return ConditionalPolicy{}, fmt.Errorf("unexpected nil marker for %s", conditionalPolicyMarker)
		}
		return *marker, nil
	default:
		return ConditionalPolicy{}, fmt.Errorf("unexpected marker value %T for %s", raw, conditionalPolicyMarker)
	}
}

func asIfThenOnlyFields(raw any) (IfThenOnlyFields, error) {
	switch marker := raw.(type) {
	case IfThenOnlyFields:
		return marker, nil
	case *IfThenOnlyFields:
		if marker == nil {
			return IfThenOnlyFields{}, fmt.Errorf("unexpected nil marker for %s", ifThenOnlyFieldsMarker)
		}
		return *marker, nil
	default:
		return IfThenOnlyFields{}, fmt.Errorf("unexpected marker value %T for %s", raw, ifThenOnlyFieldsMarker)
	}
}

func applyConditionalPolicy(schema *apiextensionsv1.JSONSchemaProps, allFields []string, marker ConditionalPolicy) error {
	const conditionalField = "conditional"
	if _, err := validateFieldList(allFields, []string{conditionalField}, "fields"); err != nil {
		return err
	}

	requiredFields, err := validateFieldList(allFields, marker.Fields, "fields")
	if err != nil {
		return err
	}
	if slices.Contains(requiredFields, conditionalField) {
		return errors.New("fields: conditional cannot be required by ConditionalPolicy")
	}

	otherFields := make([]string, 0, len(allFields))
	for _, field := range allFields {
		if field != conditionalField {
			otherFields = append(otherFields, field)
		}
	}

	conditionalRule := "true"
	if len(otherFields) > 0 {
		conditionalRule = fmt.Sprintf("%s == 0", fieldsToOneOfCelRuleStr(otherFields))
	}
	if err := (crdmarkers.XValidation{
		Rule:    fmt.Sprintf("has(self.%s) ? %s : true", conditionalField, conditionalRule),
		Message: "conditional cannot be set with any other field",
	}).ApplyToSchema(nil, schema); err != nil {
		return err
	}

	if len(requiredFields) == 0 {
		return nil
	}

	var requiredRule string
	message := marker.Message
	if len(requiredFields) == 1 {
		requiredRule = fmt.Sprintf("has(self.%s)", requiredFields[0])
		if message == "" {
			message = fmt.Sprintf("%s: Required value", requiredFields[0])
		}
	} else {
		requiredRule = fmt.Sprintf("%s == %d", fieldsToOneOfCelRuleStr(requiredFields), len(requiredFields))
		if message == "" {
			message = fmt.Sprintf("all fields in %v must be set", requiredFields)
		}
	}
	return crdmarkers.XValidation{
		Rule:    fmt.Sprintf("has(self.%s) ? true : %s", conditionalField, requiredRule),
		Message: message,
	}.ApplyToSchema(nil, schema)
}

func applyAtLeastOneFieldSet(schema *apiextensionsv1.JSONSchemaProps, allFields []string, marker AtLeastOneFieldSet) error {
	fields, err := resolveFields(allFields, marker.Fields, marker.Exclude)
	if err != nil {
		return err
	}
	if len(fields) == 0 {
		return errors.New("AtLeastOneFieldSet resolved to zero fields")
	}

	message := marker.Message
	if message == "" {
		message = fmt.Sprintf("at least one of the fields in %v must be set", fields)
	}

	return crdmarkers.XValidation{
		Rule:    fmt.Sprintf("%s >= 1", fieldsToOneOfCelRuleStr(fields)),
		Message: message,
	}.ApplyToSchema(nil, schema)
}

func applyIfThenOnlyFields(schema *apiextensionsv1.JSONSchemaProps, allFields []string, marker IfThenOnlyFields) error {
	if strings.TrimSpace(marker.If) == "" {
		return errors.New("IfThenOnlyFields requires 'if'")
	}
	if len(marker.Fields) == 0 {
		return errors.New("IfThenOnlyFields requires at least one field")
	}

	allowedFields, err := validateFieldList(allFields, dedupeAndSort(marker.Fields), "fields")
	if err != nil {
		return err
	}

	allowed := make(map[string]struct{}, len(allowedFields))
	for _, field := range allowedFields {
		allowed[field] = struct{}{}
	}

	disallowedFields := make([]string, 0, len(allFields))
	for _, field := range allFields {
		if _, ok := allowed[field]; !ok {
			disallowedFields = append(disallowedFields, field)
		}
	}
	if len(disallowedFields) == 0 {
		return nil
	}

	message := marker.Message
	if message == "" {
		message = fmt.Sprintf("only fields in %v may be set when %s", allowedFields, marker.If)
	}

	return crdmarkers.XValidation{
		Rule:    fmt.Sprintf("%s ? %s == 0 : true", marker.If, fieldsToOneOfCelRuleStr(disallowedFields)),
		Message: message,
	}.ApplyToSchema(nil, schema)
}

func applyOverrideXValidation(schema *apiextensionsv1.JSONSchemaProps, override OverrideXValidation) error {
	if strings.TrimSpace(override.MessageContains) == "" {
		return errors.New("OverrideXValidation requires messageContains")
	}

	matches := make([]int, 0, 1)
	for i, validation := range schema.XValidations {
		if strings.Contains(validation.Message, override.MessageContains) {
			matches = append(matches, i)
		}
	}

	if len(matches) != 1 {
		return fmt.Errorf("OverrideXValidation matched %d rules for messageContains %q, expected exactly 1", len(matches), override.MessageContains)
	}

	if strings.TrimSpace(override.Rule) == "" {
		schema.XValidations = append(schema.XValidations[:matches[0]], schema.XValidations[matches[0]+1:]...)
		return nil
	}

	replaced, err := overrideValidationRule(schema.XValidations[matches[0]], override)
	if err != nil {
		return err
	}
	schema.XValidations[matches[0]] = replaced
	return nil
}

func applyPostSchemaMarkersToCRD(parser *crd.Parser, crdObj *apiextensionsv1.CustomResourceDefinition, groupKind schema.GroupKind) error {
	for i := range crdObj.Spec.Versions {
		versionSpec := &crdObj.Spec.Versions[i]
		if versionSpec.Schema == nil || versionSpec.Schema.OpenAPIV3Schema == nil {
			continue
		}

		rootType, ok := rootTypeForCRDVersion(parser, groupKind, versionSpec.Name)
		if !ok {
			continue
		}

		inProgress := map[crd.TypeIdent]bool{}
		if err := applyPostSchemaMarkersForType(parser, rootType, versionSpec.Schema.OpenAPIV3Schema, inProgress); err != nil {
			return fmt.Errorf("%s: %w", rootType, err)
		}
	}

	return nil
}

func rootTypeForCRDVersion(parser *crd.Parser, groupKind schema.GroupKind, version string) (crd.TypeIdent, bool) {
	for pkg, gv := range parser.GroupVersions {
		if gv.Group != groupKind.Group || gv.Version != version {
			continue
		}

		typ := crd.TypeIdent{
			Package: pkg,
			Name:    groupKind.Kind,
		}
		if parser.LookupType(pkg, groupKind.Kind) != nil {
			return typ, true
		}
	}

	return crd.TypeIdent{}, false
}

func applyPostSchemaMarkersForType(
	parser *crd.Parser,
	typ crd.TypeIdent,
	schema *apiextensionsv1.JSONSchemaProps,
	inProgress map[crd.TypeIdent]bool,
) error {
	if schema == nil {
		return nil
	}
	if inProgress[typ] {
		return nil
	}

	info := parser.LookupType(typ.Package, typ.Name)
	if info == nil {
		return nil
	}

	inProgress[typ] = true
	defer delete(inProgress, typ)

	for _, field := range info.Fields {
		fieldName, inline, include := jsonFieldInfo(field.Tag)
		if !include {
			continue
		}

		expr := field.RawField.Type
		list, isList := expr.(*ast.ArrayType)
		if isList {
			expr = list.Elt
		}
		fieldType, ok := typeIdentForExpr(parser, typ.Package, expr)
		if !ok {
			continue
		}

		if inline {
			if err := applyPostSchemaMarkersForType(parser, fieldType, schema, inProgress); err != nil {
				return err
			}
			continue
		}

		fieldSchema, ok := schema.Properties[fieldName]
		if !ok {
			continue
		}
		// Markers on a list's element type apply to the item schema.
		target := &fieldSchema
		if isList {
			if fieldSchema.Items == nil || fieldSchema.Items.Schema == nil {
				continue
			}
			target = fieldSchema.Items.Schema
		}
		if err := applyPostSchemaMarkersForType(parser, fieldType, target, inProgress); err != nil {
			return err
		}
		schema.Properties[fieldName] = fieldSchema
	}

	if rawMarkers, ok := info.Markers[overrideXValidationMarker]; ok {
		for _, raw := range rawMarkers {
			marker, err := asOverrideXValidation(raw)
			if err != nil {
				return err
			}
			if err := applyOverrideXValidation(schema, marker); err != nil {
				return err
			}
		}
	}

	if rawMarkers, ok := info.Markers[ifThenOnlyFieldsMarker]; ok {
		allFields := sortedPropertyNames(schema)
		for _, raw := range rawMarkers {
			marker, err := asIfThenOnlyFields(raw)
			if err != nil {
				return err
			}
			if err := applyIfThenOnlyFields(schema, allFields, marker); err != nil {
				return err
			}
		}
	}

	if rawMarkers, ok := info.Markers[conditionalPolicyMarker]; ok {
		allFields := sortedPropertyNames(schema)
		for _, raw := range rawMarkers {
			marker, err := asConditionalPolicy(raw)
			if err != nil {
				return err
			}
			if err := applyConditionalPolicy(schema, allFields, marker); err != nil {
				return err
			}
		}
	}

	return nil
}

func resolveFields(allFields, includes, excludes []string) ([]string, error) {
	var err error
	includes, err = normalizeFieldList(includes, "fields")
	if err != nil {
		return nil, err
	}
	excludes, err = normalizeFieldList(excludes, "exclude")
	if err != nil {
		return nil, err
	}

	if len(includes) > 0 {
		includes, err = validateFieldList(allFields, includes, "fields")
		if err != nil {
			return nil, err
		}
	}

	if len(excludes) > 0 {
		excludes, err = validateFieldList(allFields, excludes, "exclude")
		if err != nil {
			return nil, err
		}
	}

	if len(includes) == 0 {
		includes = append([]string(nil), allFields...)
	}

	excluded := make(map[string]struct{}, len(excludes))
	for _, field := range excludes {
		excluded[field] = struct{}{}
	}

	result := make([]string, 0, len(includes))
	for _, field := range includes {
		if _, ok := excluded[field]; !ok {
			result = append(result, field)
		}
	}

	return result, nil
}

func normalizeFieldList(fields []string, listName string) ([]string, error) {
	fields = dedupeAndSort(fields)
	for _, field := range fields {
		if strings.Contains(field, ".") {
			return nil, fmt.Errorf("%s: cannot reference nested fields: %s", listName, strings.Join(fields, ","))
		}
	}
	return fields, nil
}

func validateFieldList(allFields []string, fields []string, listName string) ([]string, error) {
	fields, err := normalizeFieldList(fields, listName)
	if err != nil {
		return nil, err
	}
	if len(fields) == 0 {
		return fields, nil
	}

	all := make(map[string]struct{}, len(allFields))
	for _, name := range allFields {
		all[name] = struct{}{}
	}

	for _, field := range fields {
		if _, ok := all[field]; !ok {
			return nil, fmt.Errorf("%s: unknown field %q", listName, field)
		}
	}

	return fields, nil
}

func dedupeAndSort(in []string) []string {
	if len(in) == 0 {
		return nil
	}

	seen := make(map[string]struct{}, len(in))
	out := make([]string, 0, len(in))
	for _, v := range in {
		v = strings.TrimSpace(v)
		if v == "" {
			continue
		}
		if _, ok := seen[v]; ok {
			continue
		}
		seen[v] = struct{}{}
		out = append(out, v)
	}
	slices.Sort(out)
	return out
}

func sortedPropertyNames(schema *apiextensionsv1.JSONSchemaProps) []string {
	namesSet := map[string]struct{}{}
	for name := range schema.Properties {
		namesSet[name] = struct{}{}
	}

	var collect func(items []apiextensionsv1.JSONSchemaProps)
	collect = func(items []apiextensionsv1.JSONSchemaProps) {
		for _, item := range items {
			for name := range item.Properties {
				namesSet[name] = struct{}{}
			}
			if len(item.AllOf) > 0 {
				collect(item.AllOf)
			}
		}
	}
	collect(schema.AllOf)

	names := make([]string, 0, len(namesSet))
	for name := range namesSet {
		names = append(names, name)
	}
	slices.Sort(names)
	return names
}

func allJSONFieldNamesForType(
	parser *crd.Parser,
	typ crd.TypeIdent,
	info *markers.TypeInfo,
	fieldCache map[crd.TypeIdent][]string,
	inProgress map[crd.TypeIdent]bool,
) ([]string, error) {
	if cached, ok := fieldCache[typ]; ok {
		return append([]string(nil), cached...), nil
	}

	if inProgress[typ] {
		return nil, fmt.Errorf("%s: recursive inline embedding detected", typ)
	}

	if _, isStruct := info.RawSpec.Type.(*ast.StructType); !isStruct {
		return nil, fmt.Errorf("%s marker is only supported on struct types", typ)
	}

	inProgress[typ] = true
	defer delete(inProgress, typ)

	fieldSet := map[string]struct{}{}
	for _, field := range info.Fields {
		fieldName, inline, include := jsonFieldInfo(field.Tag)
		if !include {
			continue
		}

		if inline {
			embeddedType, ok := typeIdentForExpr(parser, typ.Package, field.RawField.Type)
			if !ok {
				continue
			}

			parser.NeedPackage(embeddedType.Package)
			embeddedInfo := parser.LookupType(embeddedType.Package, embeddedType.Name)
			if embeddedInfo == nil {
				continue
			}

			embeddedFields, err := allJSONFieldNamesForType(parser, embeddedType, embeddedInfo, fieldCache, inProgress)
			if err != nil {
				return nil, err
			}
			for _, embeddedField := range embeddedFields {
				fieldSet[embeddedField] = struct{}{}
			}
			continue
		}

		fieldSet[fieldName] = struct{}{}
	}

	fields := make([]string, 0, len(fieldSet))
	for field := range fieldSet {
		fields = append(fields, field)
	}
	slices.Sort(fields)

	fieldCache[typ] = fields
	return append([]string(nil), fields...), nil
}

func jsonFieldInfo(tag reflect.StructTag) (name string, inline bool, include bool) {
	jsonTag, hasTag := tag.Lookup("json")
	if !hasTag {
		return "", false, false
	}

	jsonOpts := strings.Split(jsonTag, ",")
	if len(jsonOpts) == 1 && jsonOpts[0] == "-" {
		return "", false, false
	}

	if slices.Contains(jsonOpts[1:], "inline") {
		inline = true
	}

	name = jsonOpts[0]
	inline = inline || name == ""
	if inline {
		return "", true, true
	}

	return name, false, true
}

func typeIdentForExpr(parser *crd.Parser, contextPkg *loader.Package, expr ast.Expr) (crd.TypeIdent, bool) {
	if contextPkg == nil {
		return crd.TypeIdent{}, false
	}

	contextPkg.NeedTypesInfo()
	goType := contextPkg.TypesInfo.TypeOf(expr)
	if goType == nil {
		return crd.TypeIdent{}, false
	}

	for {
		goType = types.Unalias(goType)

		switch typed := goType.(type) {
		case *types.Pointer:
			goType = typed.Elem()
		case *types.Named:
			obj := typed.Obj()
			if obj == nil || obj.Pkg() == nil {
				return crd.TypeIdent{}, false
			}

			typePkg := packageForPath(parser, contextPkg, obj.Pkg().Path())
			if typePkg == nil {
				return crd.TypeIdent{}, false
			}

			return crd.TypeIdent{
				Package: typePkg,
				Name:    obj.Name(),
			}, true
		default:
			return crd.TypeIdent{}, false
		}
	}
}

// importedDescriptionOverride shortens an imported symbol's description, keyed
// by Go symbol so every inlined use inherits it.
type importedDescriptionOverride struct {
	pkgPath  string
	typeName string
	field    string // empty targets the type's own description
	doc      string
}

var importedDescriptionOverrides = []importedDescriptionOverride{
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderName",
		doc:      "HTTP header name; HTTP/2 pseudo-headers (`:name`) are not supported",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "BackendObjectReference",
		field:    "Group",
		doc:      "API group of the referent; empty selects the core API group",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "BackendObjectReference",
		field:    "Kind",
		doc:      "Kind of the referent. Defaults to `Service`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "BackendObjectReference",
		field:    "Namespace",
		doc:      "Namespace of the referent; defaults to the local namespace. Cross-namespace references require a ReferenceGrant in the target namespace",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "BackendObjectReference",
		field:    "Port",
		doc:      "Destination port; required when the referent is a `Service`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderMatch",
		field:    "Type",
		doc:      "How to match against the header value: `Exact` (default) or `RegularExpression`. The regex dialect is implementation-specific",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderMatch",
		field:    "Name",
		doc:      "Header name, case-insensitive; for duplicate names only the first entry is used",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderMatch",
		field:    "Value",
		doc:      "Value of the HTTP header to match",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeader",
		field:    "Name",
		doc:      "Name of the HTTP header, case-insensitive",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeader",
		field:    "Value",
		doc:      "Value for the HTTP header",
	},
	{
		pkgPath:  "k8s.io/api/core/v1",
		typeName: "LocalObjectReference",
		field:    "Name",
		doc:      "Name of the referent",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "AllowOrigins",
		doc:      "Origins allowed to share the response, each as `<scheme>://<host>(:<port>)`; the host may use the `*` wildcard, and a bare `*` allows all origins. Sets `Access-Control-Allow-Origin`. When credentials are allowed, a specific origin is echoed instead of `*`. Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "AllowMethods",
		doc:      "HTTP methods allowed for the resource, or `*` for all. CORS-safelisted methods (`GET`, `HEAD`, `POST`) are always allowed. Sets `Access-Control-Allow-Methods`. Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "AllowHeaders",
		doc:      "Request headers allowed when accessing the resource, or `*` for all. Sets `Access-Control-Allow-Headers`. Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "ExposeHeaders",
		doc:      "Response headers exposed to client scripts, or `*` for all. Sets `Access-Control-Expose-Headers`. Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPRouteRetry",
		field:    "Backoff",
		doc:      "Minimum duration to wait between retry attempts, in Gateway API Duration format. Implementations may add jitter or use exponential backoff, and must not exceed a configured request timeout. Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		field:    "Namespace",
		doc:      "Namespace of the referent. Defaults to the Route's local namespace. Cross-namespace references must be explicitly allowed, for example by a Gateway listener's `allowedRoutes`. Support: Core",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		field:    "SectionName",
		doc:      "Name of a section within the target resource, for example a Gateway Listener name or Service port name. Empty references the entire resource. Support: Core",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		field:    "Port",
		doc:      "Port this Route targets on the parent, interpreted per parent kind (for example a Gateway listener port or Service port). Support: Extended",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "PolicyAncestorStatus",
		doc:      "Status of a policy with respect to an associated ancestor resource, usually a Gateway",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "PolicyAncestorStatus",
		field:    "Conditions",
		doc:      "Conditions describing the status of the policy for this ancestor",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "PolicyStatus",
		field:    "Ancestors",
		doc:      "Ancestor resources (usually Gateways) associated with the policy, with the policy's status for each. At most 16 entries; an empty list means the policy is not relevant to any ancestor",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "BackendObjectReference",
		field:    "Name",
		doc:      "Name of the referent",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "RouteParentStatus",
		field:    "Conditions",
		doc:      "Conditions describing the route's status for this parent, such as `Accepted` and `ResolvedRefs`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "RouteParentStatus",
		field:    "ControllerName",
		doc:      "Controller that wrote this status, as `DOMAIN/PATH`; matches the GatewayClass `controllerName`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "PolicyAncestorStatus",
		field:    "ControllerName",
		doc:      "Controller that wrote this status, as `DOMAIN/PATH`; matches the GatewayClass `controllerName`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderFilter",
		field:    "Remove",
		doc:      "Header names to remove, case-insensitive",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderFilter",
		field:    "Add",
		doc:      "Headers to add; values are appended to any existing values of the same header",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderFilter",
		field:    "Set",
		doc:      "Headers to set, replacing any existing values",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeader",
		doc:      "HTTP header name and value",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPHeaderMatch",
		doc:      "Matches an HTTP header by name and value",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "Condition",
		field:    "Reason",
		doc:      "Programmatic CamelCase identifier for the reason of the last transition",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "Condition",
		field:    "ObservedGeneration",
		doc:      "`.metadata.generation` the condition was set based on",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "Condition",
		field:    "LastTransitionTime",
		doc:      "Last time the condition changed status",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "Condition",
		field:    "Message",
		doc:      "Human-readable details about the transition; may be empty",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		doc:      "Reference to a parent object, usually a Gateway",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		field:    "Kind",
		doc:      "Kind of the parent. Defaults to `Gateway`",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "ParentReference",
		field:    "Group",
		doc:      "API group of the parent. Defaults to `gateway.networking.k8s.io`; set to \"\" for the core group",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "MaxAge",
		doc:      "Seconds a client may cache preflight results (`Access-Control-Max-Age`). Defaults to 5",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPCORSFilter",
		field:    "AllowCredentials",
		doc:      "Whether cross-origin requests may include credentials (`Access-Control-Allow-Credentials: true`)",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPRouteRetryStatusCode",
		doc:      "HTTP status code to retry (400-599). Retry 4xx codes with care",
	},
	{
		pkgPath:  "sigs.k8s.io/gateway-api/apis/v1",
		typeName: "HTTPRouteRetry",
		field:    "Attempts",
		doc:      "Maximum retries per request, in addition to the initial attempt",
	},
	{
		pkgPath:  "k8s.io/api/core/v1",
		typeName: "EnvVar",
		field:    "Value",
		doc:      "Variable value. `$(VAR_NAME)` references to previously defined variables are expanded; `$$` escapes them. Defaults to \"\"",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "LabelSelector",
		field:    "MatchLabels",
		doc:      "Map of label key/value pairs, each equivalent to an `In` requirement with a single value. Requirements are ANDed",
	},
	{
		pkgPath:  "k8s.io/apimachinery/pkg/apis/meta/v1",
		typeName: "LabelSelectorRequirement",
		field:    "Values",
		doc:      "Values for the operator: non-empty for In and NotIn, empty for Exists and DoesNotExist",
	},
}

func applyImportedDescriptionOverrides(parser *crd.Parser, roots []*loader.Package) error {
	for _, o := range importedDescriptionOverrides {
		pkg := importedPackageForPath(parser, roots, o.pkgPath)
		if pkg == nil {
			_, _ = fmt.Fprintf(os.Stderr, "warning: package %q not imported by any root; skipping imported description override\n", o.pkgPath)
			continue
		}
		parser.NeedPackage(pkg)

		info := parser.LookupType(pkg, o.typeName)
		if info == nil {
			return fmt.Errorf("type %s.%s not found", o.pkgPath, o.typeName)
		}

		if o.field == "" {
			info.Doc = o.doc
			continue
		}

		idx := slices.IndexFunc(info.Fields, func(field markers.FieldInfo) bool {
			return field.Name == o.field
		})
		if idx < 0 {
			return fmt.Errorf("field %s.%s.%s not found", o.pkgPath, o.typeName, o.field)
		}
		info.Fields[idx].Doc = o.doc
	}
	return nil
}

func importedPackageForPath(parser *crd.Parser, roots []*loader.Package, pkgPath string) *loader.Package {
	for _, root := range roots {
		if pkg := packageForPath(parser, root, pkgPath); pkg != nil {
			return pkg
		}
	}
	return nil
}

func packageForPath(parser *crd.Parser, contextPkg *loader.Package, pkgPath string) *loader.Package {
	targetPath := loader.NonVendorPath(pkgPath)
	if loader.NonVendorPath(contextPkg.PkgPath) == targetPath {
		return contextPkg
	}

	if imported := contextPkg.Imports()[targetPath]; imported != nil {
		return imported
	}

	for _, imported := range contextPkg.Imports() {
		if loader.NonVendorPath(imported.PkgPath) == targetPath {
			return imported
		}
	}

	for typ := range parser.Types {
		if loader.NonVendorPath(typ.Package.PkgPath) == targetPath {
			return typ.Package
		}
	}

	return nil
}

func fieldsToOneOfCelRuleStr(fields []string) string {
	var builder strings.Builder
	builder.WriteString("[")
	for i, field := range fields {
		if i > 0 {
			builder.WriteString(",")
		}
		builder.WriteString("has(self.")
		builder.WriteString(field)
		builder.WriteString(")")
	}
	builder.WriteString("].filter(x,x==true).size()")
	return builder.String()
}

func overrideValidationRule(existing apiextensionsv1.ValidationRule, override OverrideXValidation) (apiextensionsv1.ValidationRule, error) {
	result := existing
	result.Rule = override.Rule
	if override.Message != "" {
		result.Message = override.Message
	}
	if override.MessageExpression != "" {
		result.MessageExpression = override.MessageExpression
	}
	if override.Reason != "" {
		switch override.Reason {
		case string(apiextensionsv1.FieldValueRequired), string(apiextensionsv1.FieldValueInvalid), string(apiextensionsv1.FieldValueForbidden), string(apiextensionsv1.FieldValueDuplicate):
			reason := apiextensionsv1.FieldValueErrorReason(override.Reason)
			result.Reason = &reason
		default:
			return apiextensionsv1.ValidationRule{}, fmt.Errorf("invalid reason %s, valid values are %s, %s, %s and %s", override.Reason, apiextensionsv1.FieldValueRequired, apiextensionsv1.FieldValueInvalid, apiextensionsv1.FieldValueForbidden, apiextensionsv1.FieldValueDuplicate)
		}
	}
	if override.FieldPath != "" {
		result.FieldPath = override.FieldPath
	}
	if override.OptionalOldSelf != nil {
		result.OptionalOldSelf = override.OptionalOldSelf
	}
	return result, nil
}

// controllerToolsVersion returns the controller-tools version recorded in the
// build info, so the CRD annotation tracks the library actually used.
func controllerToolsVersion(bi *debug.BuildInfo) string {
	if bi != nil {
		for _, dep := range bi.Deps {
			if dep.Path == "sigs.k8s.io/controller-tools" {
				if dep.Replace != nil {
					return dep.Replace.Version
				}
				return dep.Version
			}
		}
	}
	return "unknown"
}

func addAttribution(crd *apiextensionsv1.CustomResourceDefinition) {
	if crd.ObjectMeta.Annotations == nil {
		crd.ObjectMeta.Annotations = map[string]string{}
	}
	bi, _ := debug.ReadBuildInfo()
	crd.ObjectMeta.Annotations["controller-gen.kubebuilder.io/version"] = controllerToolsVersion(bi)
}

func removeDescriptionFromMetadata(crd *apiextensionsv1.CustomResourceDefinition) {
	for _, versionSpec := range crd.Spec.Versions {
		if versionSpec.Schema != nil {
			removeDescriptionFromMetadataProps(versionSpec.Schema.OpenAPIV3Schema)
		}
	}
}

func removeDescriptionFromMetadataProps(schema *apiextensionsv1.JSONSchemaProps) {
	metadataSchema, ok := schema.Properties["metadata"]
	if !ok {
		return
	}
	if metadataSchema.Description == "" {
		return
	}
	metadataSchema.Description = ""
	schema.Properties["metadata"] = metadataSchema
}

func marshalCRD(crd *apiextensionsv1.CustomResourceDefinition) ([]byte, error) {
	type output struct {
		APIVersion string                                       `json:"apiVersion"`
		Kind       string                                       `json:"kind"`
		Metadata   map[string]any                               `json:"metadata,omitempty"`
		Spec       apiextensionsv1.CustomResourceDefinitionSpec `json:"spec"`
	}

	metadataBytes, err := yaml.Marshal(crd.ObjectMeta)
	if err != nil {
		return nil, err
	}

	metadata := map[string]any{}
	if err := yaml.Unmarshal(metadataBytes, &metadata); err != nil {
		return nil, err
	}
	delete(metadata, "creationTimestamp")

	out, err := yaml.Marshal(output{
		APIVersion: crd.APIVersion,
		Kind:       crd.Kind,
		Metadata:   metadata,
		Spec:       crd.Spec,
	})
	if err != nil {
		return nil, err
	}

	if bytes.HasPrefix(out, []byte("---\n")) {
		return out, nil
	}

	return append([]byte("---\n"), out...), nil
}
