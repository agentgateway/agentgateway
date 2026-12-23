package testutils

import (
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"path/filepath"
	"strings"

	"github.com/ghodss/yaml"
	"istio.io/istio/pkg/config/crd"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/common"
)

var ErrNoFilesFound = errors.New("no k8s files found")

// FileContentTransformer is a function that transforms a file's contents
type FileContentTransformer func(content string) string

func LoadFromFiles(filename string, scheme *runtime.Scheme, validator *crd.Validator) ([]common.KubeObject, error) {
	return LoadFromFileWithTransform(filename, scheme, validator, nil)
}

func LoadFromBytes(contents []byte, scheme *runtime.Scheme, validator *crd.Validator) ([]common.KubeObject, error) {
	return LoadFromBytesWithTransform(contents, scheme, validator, nil)
}

func LoadFromFileWithTransform(
	filename string,
	scheme *runtime.Scheme,
	validator *crd.Validator,
	transformer FileContentTransformer,
) ([]common.KubeObject, error) {
	fileOrDir, err := os.Stat(filename)
	if err != nil {
		return nil, err
	}

	var yamlFiles []string
	if fileOrDir.IsDir() {
		slog.Debug("looking for YAML files", "path", fileOrDir.Name())
		err := filepath.WalkDir(filename, func(path string, d fs.DirEntry, _ error) error {
			if strings.HasSuffix(path, ".yml") || strings.HasSuffix(path, ".yaml") {
				yamlFiles = append(yamlFiles, path)
			}
			return nil
		})
		if err != nil {
			return nil, err
		}
	} else {
		yamlFiles = append(yamlFiles, filename)
	}

	if len(yamlFiles) == 0 {
		return nil, ErrNoFilesFound
	}

	slog.Debug("user configuration YAML files found", "files", yamlFiles)

	var resources []common.KubeObject
	for _, file := range yamlFiles {
		objs, err := parseFile(file, scheme, validator, transformer)
		if err != nil {
			return nil, err
		}
		clientObjs, err := clientObjects(objs)
		if err != nil {
			return nil, err
		}
		resources = append(resources, clientObjs...)
	}

	return resources, nil
}

func LoadFromBytesWithTransform(
	contents []byte,
	scheme *runtime.Scheme,
	validator *crd.Validator,
	transformer FileContentTransformer,
) ([]common.KubeObject, error) {
	objs, err := parseBytes(contents, scheme, validator, transformer)
	if err != nil {
		return nil, err
	}
	return clientObjects(objs)
}

func clientObjects(objs []runtime.Object) ([]common.KubeObject, error) {
	var resources []common.KubeObject
	for _, obj := range objs {
		clientObj, ok := obj.(common.KubeObject)
		if !ok {
			return nil, fmt.Errorf("cannot convert runtime.Object to common.KubeObject: %+v", obj)
		}

		_, isGwc := clientObj.(*gwv1.GatewayClass)
		if !isGwc && clientObj.GetNamespace() == "" {
			// fill in default namespace
			clientObj.SetNamespace(GetDefaultNamespace())
		}
		resources = append(resources, clientObj)
	}
	return resources, nil
}

func parseFile(
	filename string,
	scheme *runtime.Scheme,
	validator *crd.Validator,
	transformer FileContentTransformer,
) ([]runtime.Object, error) {
	file, err := os.ReadFile(filename)
	if err != nil {
		return nil, err
	}
	return parseBytes(file, scheme, validator, transformer)
}

func parseBytes(
	contents []byte,
	scheme *runtime.Scheme,
	validator *crd.Validator,
	transformer FileContentTransformer,
) ([]runtime.Object, error) {
	file := contents
	if transformer != nil {
		file = []byte(transformer(string(file)))
	}

	type metaOnly struct {
		metav1.TypeMeta   `json:",inline"`
		metav1.ObjectMeta `json:"metadata" protobuf:"bytes,1,opt,name=metadata"`
	}

	// Split into individual YAML documents
	resourceYamlStrings := bytes.Split(file, []byte("\n---\n"))

	// Create resources from YAML documents
	var genericResources []runtime.Object
	for _, objYaml := range resourceYamlStrings {
		// Skip empty documents
		if len(bytes.TrimSpace(objYaml)) == 0 {
			continue
		}

		var meta metaOnly
		if err := yaml.Unmarshal(objYaml, &meta); err != nil {
			slog.Warn("failed to parse resource metadata, skipping YAML document",
				"data", truncateString(string(objYaml), 100),
			)
			continue
		}
		if meta.APIVersion == "" && meta.Kind == "" && meta.Name == "" {
			continue
		}

		gvk := schema.FromAPIVersionAndKind(meta.APIVersion, meta.Kind)
		obj, err := scheme.New(gvk)
		if err != nil {
			slog.Warn("unknown resource kind",
				"gvk", gvk.String(),
				"data", truncateString(string(objYaml), 100),
			)
			continue
		}

		if err := validator.ValidateCustomResourceYAML(string(objYaml), nil); err != nil {
			return nil, err
		}

		if err := yaml.Unmarshal(objYaml, obj); err != nil {
			slog.Warn("failed to parse resource YAML",
				"error", err,
				"gvk", gvk.String(),
				"resource_id", obj.(common.KubeObject).GetName()+"."+obj.(common.KubeObject).GetNamespace(),
				"data", truncateString(string(objYaml), 100),
			)
			continue
		}

		genericResources = append(genericResources, obj)
	}

	return genericResources, nil
}

func truncateString(str string, num int) string {
	result := str
	if len(str) > num {
		result = str[0:num] + "..."
	}
	return result
}

func ToRuntimeObjects(objs ...common.KubeObject) []runtime.Object {
	res := make([]runtime.Object, len(objs))
	for i, obj := range objs {
		res[i] = obj
	}
	return res
}
