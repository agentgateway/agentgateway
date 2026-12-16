package common

import (
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
)

// KubeObject is a Kubernetes resource with both metadata and runtime type information.
type KubeObject interface {
	metav1.Object
	runtime.Object
}
