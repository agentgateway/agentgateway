package deployer

import (
	"embed"
	"errors"
	"fmt"
	"strings"
	"text/template"

	"github.com/Masterminds/sprig/v3"
	"sigs.k8s.io/yaml"

	"github.com/agentgateway/agentgateway/controller/pkg/version"
)

//go:embed agentgateway-proxy/templates/*
var proxyTemplateFS embed.FS

func LoadAgentgatewayChart() (*template.Template, error) {
	t := template.New("agentgateway").Option("missingkey=zero")
	funcs := sprig.HermeticTxtFuncMap()
	funcs["safeLabelValue"] = safeLabelValue
	funcs["include"] = func(name string, data any) (string, error) {
		var buf strings.Builder
		err := t.ExecuteTemplate(&buf, name, data)
		return buf.String(), err
	}
	funcs["required"] = func(message string, value any) (any, error) {
		if value == nil || value == "" {
			return nil, errors.New(message)
		}
		return value, nil
	}
	funcs["toYaml"] = func(value any) (string, error) {
		data, err := yaml.Marshal(value)
		return strings.TrimSuffix(string(data), "\n"), err
	}
	funcs["fromYaml"] = func(value string) (map[string]any, error) {
		var result map[string]any
		err := yaml.Unmarshal([]byte(value), &result)
		return result, err
	}
	return t.Funcs(funcs).ParseFS(proxyTemplateFS, "agentgateway-proxy/templates/*")
}

func (d *Deployer) RenderManifest(ns, name string, vals map[string]any) ([]byte, error) {
	data := map[string]any{"Values": vals}
	if version.Version != version.UndefinedVersion {
		data["Version"] = version.Version
	}
	// Keep the install order so dependencies exist before the workload starts.
	var manifest, doc strings.Builder
	for _, file := range []string{"serviceaccount.yaml", "configmap.yaml", "xds-ca-configmap.yaml", "service.yaml", "daemonset.yaml", "deployment.yaml"} {
		doc.Reset()
		if err := d.proxyTemplates.ExecuteTemplate(&doc, file, data); err != nil {
			return nil, fmt.Errorf("failed to render %s for %s/%s: %w", file, ns, name, err)
		}
		if body := strings.TrimSpace(doc.String()); body != "" {
			fmt.Fprintf(&manifest, "---\n# Source: agentgateway/templates/%s\n%s\n\n", file, body)
		}
	}
	return []byte(manifest.String()), nil
}
