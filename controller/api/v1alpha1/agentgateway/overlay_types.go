package agentgateway

import apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"

// ObjectMetadata contains labels and annotations for metadata overlays.
type ObjectMetadata struct {
	// Labels to add to the generated resource.
	// +optional
	Labels map[string]string `json:"labels,omitempty"`

	// Annotations to add to the generated resource.
	// +optional
	Annotations map[string]string `json:"annotations,omitempty"`
}

// KubernetesResourceOverlay provides a mechanism to customize generated
// Kubernetes resources using [Strategic Merge
// Patch](https://github.com/kubernetes/community/blob/main/contributors/devel/sig-api-machinery/strategic-merge-patch.md)
// semantics.
//
// # Overlay Application Order
//
// Overlays are applied **after** all typed configuration fields have been processed.
// The full merge order is:
//
//  1. `GatewayClass` typed configuration fields, for example replicas or image settings from `parametersRef`
//  2. `Gateway` typed configuration fields from `infrastructure.parametersRef`
//  3. `GatewayClass` overlays are applied
//  4. `Gateway` overlays are applied
//
// This ordering means `Gateway`-level configuration overrides
// `GatewayClass`-level configuration
// at each stage. For example, if both levels set the same label, the Gateway value wins.
type KubernetesResourceOverlay struct {
	// `metadata` defines a subset of object metadata to be customized.
	// `labels` and `annotations` are merged with existing values. If both
	// `GatewayClass` and `Gateway` parameters define the same label or
	// annotation key, the `Gateway` value takes precedence (applied second).
	// +optional
	Metadata *ObjectMetadata `json:"metadata,omitempty"`

	// Partial resource spec merged using strategic merge patch. For a Deployment, put pod fields
	// under `template.spec`. GatewayClass overlays apply after typed fields, followed by Gateway
	// overlays. Use `$patch: delete` to remove a field or list item and `$patch: replace` to replace
	// a whole map or list.
	//
	// +optional
	// +kubebuilder:validation:Type=object
	// +kubebuilder:pruning:PreserveUnknownFields
	Spec *apiextensionsv1.JSON `json:"spec,omitempty"`
}
