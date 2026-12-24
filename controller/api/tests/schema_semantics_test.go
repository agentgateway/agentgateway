package tests

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/require"
	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	"sigs.k8s.io/yaml"

	"github.com/agentgateway/agentgateway/controller/pkg/utils/fsutils"
)

func loadGeneratedCRDs(t *testing.T) map[string]*apiextensionsv1.CustomResourceDefinition {
	t.Helper()
	dir := filepath.Join(fsutils.GetModuleRoot(), "controller/install/helm/agentgateway-crds/files/crds")
	entries, err := os.ReadDir(dir)
	require.NoError(t, err)
	crds := map[string]*apiextensionsv1.CustomResourceDefinition{}
	for _, e := range entries {
		if e.IsDir() || filepath.Ext(e.Name()) != ".yaml" {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(dir, e.Name()))
		require.NoError(t, err)
		crd := &apiextensionsv1.CustomResourceDefinition{}
		require.NoError(t, yaml.Unmarshal(raw, crd))
		crds[crd.Spec.Names.Kind] = crd
	}
	require.NotEmpty(t, crds)
	return crds
}

func TestModelSelectableFields(t *testing.T) {
	model := loadGeneratedCRDs(t)["AgentgatewayModel"]
	require.NotNil(t, model)
	var paths []string
	for _, f := range model.Spec.Versions[0].SelectableFields {
		paths = append(paths, f.JSONPath)
	}
	require.Contains(t, paths, ".spec.provider")
	require.Contains(t, paths, ".spec.visibility")
	require.Contains(t, paths, ".spec.match.model")
}

// Every list in the CRD schemas must declare an explicit SSA merge semantics.
func TestAllListsDeclareListType(t *testing.T) {
	for kind, crd := range loadGeneratedCRDs(t) {
		t.Run(kind, func(t *testing.T) {
			var missing []string
			for _, v := range crd.Spec.Versions {
				if v.Schema == nil || v.Schema.OpenAPIV3Schema == nil {
					continue
				}
				root := *v.Schema.OpenAPIV3Schema
				for name, prop := range root.Properties {
					if name == "metadata" {
						continue
					}
					collectListsMissingListType(name, prop, &missing)
				}
			}
			require.Empty(t, missing, "lists without x-kubernetes-list-type")
		})
	}
}

func collectListsMissingListType(path string, schema apiextensionsv1.JSONSchemaProps, missing *[]string) {
	if schema.Type == "array" || schema.Items != nil {
		if schema.XListType == nil {
			*missing = append(*missing, path)
		}
		if schema.Items != nil && schema.Items.Schema != nil {
			collectListsMissingListType(path+"[]", *schema.Items.Schema, missing)
		}
	}
	for name, prop := range schema.Properties {
		collectListsMissingListType(path+"."+name, prop, missing)
	}
	if schema.AdditionalProperties != nil && schema.AdditionalProperties.Schema != nil {
		collectListsMissingListType(path+"{}", *schema.AdditionalProperties.Schema, missing)
	}
}
