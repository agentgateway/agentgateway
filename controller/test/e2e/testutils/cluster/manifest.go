//go:build e2e

package cluster

import (
	"context"
	"fmt"
	"io"
	"os"
	"strings"

	corev1 "k8s.io/api/core/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/util/yaml"
	"k8s.io/client-go/dynamic"
)

func (c *Context) ApplyYAMLFiles(ctx context.Context, files ...string) error {
	for _, file := range files {
		data, err := os.ReadFile(file)
		if err != nil {
			return err
		}
		if err := c.ApplyYAML(ctx, string(data)); err != nil {
			return fmt.Errorf("apply %s: %w", file, err)
		}
	}
	return nil
}

func (c *Context) ApplyYAML(ctx context.Context, contents ...string) error {
	return c.forEachResource(ctx, contents, func(r dynamic.ResourceInterface, obj *unstructured.Unstructured) error {
		_, err := r.Apply(ctx, obj.GetName(), obj, metav1.ApplyOptions{FieldManager: "agentgateway-ci", Force: true})
		if err == nil && obj.GetKind() == "CustomResourceDefinition" {
			c.mapper.ResetWithContext(ctx)
		}
		return err
	})
}

func (c *Context) DeleteYAML(ctx context.Context, contents ...string) error {
	return c.forEachResource(ctx, contents, func(r dynamic.ResourceInterface, obj *unstructured.Unstructured) error {
		// Test namespaces are shared and cleaned up separately.
		if obj.GroupVersionKind() == corev1.SchemeGroupVersion.WithKind("Namespace") {
			return nil
		}
		err := r.Delete(ctx, obj.GetName(), metav1.DeleteOptions{})
		if apierrors.IsNotFound(err) {
			return nil
		}
		return err
	})
}

func (c *Context) forEachResource(ctx context.Context, contents []string, visit func(dynamic.ResourceInterface, *unstructured.Unstructured) error) error {
	for _, data := range contents {
		decoder := yaml.NewYAMLOrJSONDecoder(strings.NewReader(data), 4096)
		for {
			obj := &unstructured.Unstructured{}
			if err := decoder.Decode(&obj.Object); err == io.EOF {
				break
			} else if err != nil {
				return err
			}
			if obj.GetKind() == "" {
				continue
			}
			target, err := c.resourceFor(ctx, obj)
			if err != nil {
				return err
			}
			if err := visit(target, obj); err != nil {
				return fmt.Errorf("%s %s/%s: %w", obj.GroupVersionKind(), obj.GetNamespace(), obj.GetName(), err)
			}
		}
	}
	return nil
}

func (c *Context) resourceFor(ctx context.Context, obj *unstructured.Unstructured) (dynamic.ResourceInterface, error) {
	gvk := obj.GroupVersionKind()
	registry := c.Client.Registry()
	gvr, registered := registry.GVRFor(gvk)
	var namespaced bool
	if registered {
		namespaced = !registry.IsClusterScoped(gvr)
	} else {
		mapping, err := c.mapper.RESTMappingWithContext(ctx, gvk.GroupKind(), gvk.Version)
		if err != nil {
			return nil, fmt.Errorf("map %s: %w", gvk, err)
		}
		gvr = mapping.Resource
		namespaced = mapping.Scope.Name() == meta.RESTScopeNameNamespace
	}
	resource := c.Client.Dynamic().Resource(gvr)
	if !namespaced {
		return resource, nil
	}
	if obj.GetNamespace() == "" {
		obj.SetNamespace(corev1.NamespaceDefault)
	}
	return resource.Namespace(obj.GetNamespace()), nil
}
