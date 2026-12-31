package helm

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/google/go-cmp/cmp"
	"github.com/stretchr/testify/require"
)

// TestImageTagVPrefix verifies that image tags always have a 'v' prefix,
// regardless of whether AppVersion or explicit image.tag values include one.
func TestImageTagVPrefix(t *testing.T) {
	t.Parallel()
	charts := []struct {
		name             string
		path             string
		repository       string
		hasDefaultEnvTag bool // Whether the chart sets KGW_DEFAULT_IMAGE_TAG
	}{
		{
			name:             "agentgateway",
			path:             filepath.Join("..", "..", "install", "helm", "agentgateway"),
			repository:       "controller",
			hasDefaultEnvTag: false,
		},
	}

	testCases := []struct {
		name           string
		setValues      []string
		expectedTag    string
		expectedEnvTag string // Expected KGW_DEFAULT_IMAGE_TAG value (empty = same as expectedTag)
	}{
		{
			name:        "default AppVersion without v prefix gets v added",
			setValues:   nil, // Uses Chart.AppVersion which is "0.0.0-dev"
			expectedTag: "v0.0.0-dev",
		},
		{
			name:        "explicit tag with v prefix is not doubled",
			setValues:   []string{"image.tag=v2.0.0"},
			expectedTag: "v2.0.0",
		},
		{
			name:        "explicit tag without v prefix gets v added",
			setValues:   []string{"image.tag=1.2.3"},
			expectedTag: "v1.2.3",
		},
		{
			name:           "controller-specific tag with v prefix is not doubled",
			setValues:      []string{"controller.image.tag=v3.0.0"},
			expectedTag:    "v3.0.0",
			expectedEnvTag: "v0.0.0-dev", // KGW_DEFAULT_IMAGE_TAG falls back to AppVersion
		},
		{
			name:           "controller-specific tag without v prefix gets v added",
			setValues:      []string{"controller.image.tag=3.0.0"},
			expectedTag:    "v3.0.0",
			expectedEnvTag: "v0.0.0-dev", // KGW_DEFAULT_IMAGE_TAG falls back to AppVersion
		},
		{
			name:        "latest tag is not modified",
			setValues:   []string{"image.tag=latest"},
			expectedTag: "latest",
		},
		{
			name:        "dev tag is not modified",
			setValues:   []string{"image.tag=dev"},
			expectedTag: "dev",
		},
	}

	for _, chart := range charts {
		for _, tc := range testCases {
			testName := chart.name + "/" + tc.name
			t.Run(testName, func(t *testing.T) {
				t.Parallel()
				absHelmChartPath, err := filepath.Abs(chart.path)
				require.NoError(t, err, "failed to get absolute path for helm chart")

				_, err = os.Stat(absHelmChartPath)
				require.NoError(t, err, "helm chart not found at %s", absHelmChartPath)

				args := []string{"template", "test-release", absHelmChartPath, "--namespace", "default"}
				for _, setValue := range tc.setValues {
					args = append(args, "--set", setValue)
				}

				helmCmd := helmCommand(t, args...)
				var output bytes.Buffer
				var stderr bytes.Buffer
				helmCmd.Stdout = &output
				helmCmd.Stderr = &stderr

				err = helmCmd.Run()
				require.NoError(t, err, "helm template failed: %s", stderr.String())

				outputStr := output.String()

				expectedImageSuffix := chart.repository + ":" + tc.expectedTag
				if !strings.Contains(outputStr, expectedImageSuffix) {
					t.Errorf("expected image tag %q not found in output.\nLooking for: %s\nOutput snippet:\n%s",
						tc.expectedTag, expectedImageSuffix, extractImageLines(outputStr))
				}

				if chart.hasDefaultEnvTag {
					envTag := tc.expectedTag
					if tc.expectedEnvTag != "" {
						envTag = tc.expectedEnvTag
					}
					expectedEnvValue := "value: " + envTag
					if !strings.Contains(outputStr, expectedEnvValue) {
						t.Errorf("expected KGW_DEFAULT_IMAGE_TAG value %q not found in output", envTag)
					}
				}
			})
		}
	}
}

func TestUnsafeAdminBindAddress(t *testing.T) {
	t.Parallel()
	chartPath, err := filepath.Abs(filepath.Join("..", "..", "install", "helm", "agentgateway"))
	require.NoError(t, err)
	for _, tc := range []struct {
		name    string
		setArgs []string
		address string
	}{
		{name: "default"},
		{
			name:    "IPv4 wildcard",
			setArgs: []string{"--set-string", "controller.extraEnv.AGW_UNSAFE_ADMIN_BIND_ADDRESS=0.0.0.0"},
			address: "0.0.0.0",
		},
		{
			name:    "IPv6 wildcard",
			setArgs: []string{"--set-string", "controller.extraEnv.AGW_UNSAFE_ADMIN_BIND_ADDRESS=::"},
			address: "::",
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			args := append([]string{"template", "test-release", chartPath}, tc.setArgs...)
			output, err := helmCommand(t, args...).CombinedOutput()
			require.NoError(t, err, "%s", output)
			if tc.address == "" {
				require.NotContains(t, string(output), "AGW_UNSAFE_ADMIN_BIND_ADDRESS")
			} else {
				require.Contains(t, string(output), "- name: AGW_UNSAFE_ADMIN_BIND_ADDRESS\n              value: \""+tc.address+"\"")
			}
		})
	}
}

// extractImageLines extracts lines containing "image:" from the output for debugging
func extractImageLines(output string) string {
	var lines []string
	for line := range strings.SplitSeq(output, "\n") {
		if strings.Contains(line, "image:") {
			lines = append(lines, strings.TrimSpace(line))
		}
	}
	return strings.Join(lines, "\n")
}

func TestRBACCreate(t *testing.T) {
	t.Parallel()
	chartPath, err := filepath.Abs(filepath.Join("..", "..", "install", "helm", "agentgateway"))
	require.NoError(t, err)

	testCases := []struct {
		name                string
		setArgs             []string
		serviceAccounts     int
		clusterRoles        int
		roles               int
		clusterRoleBindings int
		roleBindings        int
	}{
		{
			name:                "default",
			serviceAccounts:     1,
			clusterRoles:        2,
			roles:               1,
			clusterRoleBindings: 2,
			roleBindings:        1,
		},
		{
			name:            "rbac disabled",
			setArgs:         []string{"--set", "rbac.create=false"},
			serviceAccounts: 1,
		},
		{
			name:         "existing service account",
			setArgs:      []string{"--set", "serviceAccount.create=false", "--set", "serviceAccount.name=external"},
			clusterRoles: 2,
			roles:        1,
		},
		{
			name:    "service account and rbac disabled",
			setArgs: []string{"--set", "serviceAccount.create=false", "--set", "rbac.create=false"},
		},
		{
			name:            "namespaced rbac disabled",
			setArgs:         []string{"--set", "rbac.create=false", "--set", "rbac.gatewayNamespaces[0]=team-a", "--set", "rbac.gatewayNamespaces[1]=team-b"},
			serviceAccounts: 1,
		},
	}

	for _, tc := range testCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			args := append([]string{"template", "test-release", chartPath, "--namespace", "default"}, tc.setArgs...)
			cmd := helmCommand(t, args...)
			output, err := cmd.CombinedOutput()
			require.NoError(t, err, "helm template failed: %s", output)

			kindCounts := make(map[string]int)
			for line := range strings.SplitSeq(string(output), "\n") {
				if kind, found := strings.CutPrefix(line, "kind: "); found {
					kindCounts[strings.TrimSpace(kind)]++
				}
			}

			require.Equal(t, tc.serviceAccounts, kindCounts["ServiceAccount"])
			require.Equal(t, tc.clusterRoles, kindCounts["ClusterRole"])
			require.Equal(t, tc.roles, kindCounts["Role"])
			require.Equal(t, tc.clusterRoleBindings, kindCounts["ClusterRoleBinding"])
			require.Equal(t, tc.roleBindings, kindCounts["RoleBinding"])
		})
	}
}

// TestHelmChartTemplate tests helm template output for agentgateway charts
// with different values configurations.
// NOTE: The test cases contain YAML blocks that are indented with 2 spaces, do not use tabs.
func TestHelmChartTemplate(t *testing.T) {
	t.Parallel()
	charts := []string{"agentgateway"}

	valuesCases := []struct {
		name          string
		filterKinds   []string
		valuesYAML    string
		expectedError string
	}{
		{
			name:       "default",
			valuesYAML: "",
		},
		{
			name: "xds-tls-enabled",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  xds:
    mode: tls
`,
		},
		{
			name: "pdb-min-available",
			filterKinds: []string{
				"PodDisruptionBudget",
			},
			valuesYAML: `controller:
  podDisruptionBudget:
    minAvailable: 1
`,
		},
		{
			name: "pdb-max-unavailable",
			filterKinds: []string{
				"PodDisruptionBudget",
			},
			valuesYAML: `controller:
  podDisruptionBudget:
    maxUnavailable: 25%
`,
		},
		{
			name: "service-full-config",
			filterKinds: []string{
				"Service",
			},
			valuesYAML: `controller:
  service:
    type: LoadBalancer
    annotations:
      service.beta.kubernetes.io/aws-load-balancer-type: nlb
      service.beta.kubernetes.io/aws-load-balancer-internal: "true"
    extraLabels:
      custom-label: custom-value
      environment: test
    clusterIP: ""
    clusterIPs:
      - 10.96.0.100
    externalIPs:
      - 203.0.113.10
      - 203.0.113.11
    loadBalancerIP: 198.51.100.1
    loadBalancerSourceRanges:
      - 10.0.0.0/8
      - 192.168.0.0/16
    loadBalancerClass: service.k8s.aws/nlb
    externalTrafficPolicy: Local
    internalTrafficPolicy: Cluster
    healthCheckNodePort: 32100
    sessionAffinity: ClientIP
    sessionAffinityConfig:
      clientIP:
        timeoutSeconds: 10800
    ipFamilies:
      - IPv4
    ipFamilyPolicy: SingleStack
    publishNotReadyAddresses: true
    allocateLoadBalancerNodePorts: false
    trafficDistribution: PreferClose
`,
		},
		{
			name: "hpa-and-vpa",
			filterKinds: []string{
				"HorizontalPodAutoscaler",
				"VerticalPodAutoscaler",
			},
			valuesYAML: `controller:
  horizontalPodAutoscaler:
    minReplicas: 1
    maxReplicas: 5
    metrics:
      - type: Resource
        resource:
          name: cpu
          target:
            type: Utilization
            averageUtilization: 80
  verticalPodAutoscaler:
    updatePolicy:
      updateMode: Auto
    resourcePolicy:
      containerPolicies:
        - containerName: "*"
          minAllowed:
            cpu: 100m
            memory: 128Mi
`,
		},
		{
			name: "priority-class-name",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  priorityClassName: system-cluster-critical
`,
		},
		{
			name: "additional-labels",
			filterKinds: []string{
				"ServiceAccount",
				"Service",
				"Deployment",
			},
			valuesYAML: `commonLabels:
    extra-label-key: extra-label-value
    another-label: "true"
`,
		},
		{
			name: "extra-containers",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  extraContainers:
    - name: httpbin
      image: kennethreitz/httpbin
      ports:
        - containerPort: 80
          name: httpbin
`,
		},
		{
			name: "extra-init-containers",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  extraInitContainers:
    - name: sleep
      image: docker.io/curlimages/curl
      command:
        - /bin/sleep
        - infinity
      imagePullPolicy: IfNotPresent
      restartPolicy: Always
`,
		},
		{
			name: "extra-env",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  extraEnv:
    LOG_FORMAT: json
    ENABLE_AUDIT: "true"
    API_TOKEN:
      valueFrom:
        secretKeyRef:
          name: agentgateway-secrets
          key: apiToken
    API_KEY:
      valueFrom:
        secretKeyRef:
          name: agentgateway-secrets
          key: apiKey
`,
		},
		{
			name: "extra-volumes",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  extraVolumeMounts:
    - name: plugin-cache
      mountPath: /var/lib/agentgateway/plugins
      readOnly: true
  extraVolumes:
    - name: plugin-cache
      secret:
        secretName: agentgateway-plugin-cache
`,
		},
		{
			name: "gateway-class-name",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `gatewayClassName: custom-agentgateway
controllerName: example.com/custom-agentgateway
`,
		},
		{
			name: "restricted-write-namespaces",
			filterKinds: []string{
				"ClusterRoleBinding",
				"RoleBinding",
			},
			valuesYAML: `rbac:
  gatewayNamespaces:
  - team-a
  - team-b
`,
		},
		{
			name: "istio-disabled",
			valuesYAML: `istio:
  enabled: false
`,
		},
		{
			name: "dns-config",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `dnsConfig:
  options:
    - name: ndots
      value: "3"
  searches:
    - example.svc.cluster.local
`,
		},
		{
			name: "topology-spread-constraints",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `topologySpreadConstraints:
  - maxSkew: 1
    topologyKey: kubernetes.io/hostname
    whenUnsatisfiable: ScheduleAnyway
    labelSelector:
      matchLabels:
        agentgateway: agentgateway
`,
		},
		{
			name: "revision-history-limit",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  revisionHistoryLimit: 3
`,
		},
		{
			name: "revision-history-limit-zero",
			filterKinds: []string{
				"Deployment",
			},
			valuesYAML: `controller:
  revisionHistoryLimit: 0
`,
		},
		{
			name: "extra-env-invalid-value-and-valuefrom",
			valuesYAML: `controller:
  extraEnv:
    BAD_ENV:
      value: "x"
      valueFrom:
        secretKeyRef:
          name: bad-secret
          key: token
`,
			expectedError: "controller.extraEnv.BAD_ENV cannot set both value and valueFrom",
		},
		{
			name: "extra-env-invalid-neither-value-nor-valuefrom",
			valuesYAML: `controller:
  extraEnv:
    BAD_ENV: {}
`,
			expectedError: "controller.extraEnv.BAD_ENV must set either value or valueFrom",
		},
		{
			name: "monitoring-enabled",
			filterKinds: []string{
				"ConfigMap",
				"PodMonitor",
				"ServiceMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  serviceMonitor:
    interval: 30s
    extraLabels:
      release: prometheus
  proxy:
    namespaceSelector:
      matchNames:
      - default
  grafanaDashboard:
    enabled: false
`,
		},
		{
			name: "monitoring-enabled-no-dashboard",
			filterKinds: []string{
				"ConfigMap",
				"PodMonitor",
				"ServiceMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  grafanaDashboard:
    enabled: false
`,
		},
		{
			name: "monitoring-enabled-no-service-monitor",
			filterKinds: []string{
				"ConfigMap",
				"PodMonitor",
				"ServiceMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  serviceMonitor:
    enabled: false
  grafanaDashboard:
    enabled: false
`,
		},
		{
			name: "monitoring-custom-proxy-namespace-selector",
			filterKinds: []string{
				"PodMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  proxy:
    namespaceSelector:
      any: true
  grafanaDashboard:
    enabled: false
`,
		},
		{
			name: "monitoring-custom-gateway-class-names",
			filterKinds: []string{
				"PodMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  proxy:
    gatewayClassNames:
    - agentgateway
    - custom-class
  grafanaDashboard:
    enabled: false
`,
		},
		{
			name: "monitoring-no-pod-monitor",
			filterKinds: []string{
				"ConfigMap",
				"PodMonitor",
				"ServiceMonitor",
			},
			valuesYAML: `monitoring:
  enabled: true
  proxy:
    podMonitor:
      enabled: false
  grafanaDashboard:
    enabled: false
`,
		},
	}

	for _, chart := range charts {
		for _, vc := range valuesCases {
			testName := chart + "/" + vc.name
			t.Run(testName, func(t *testing.T) {
				t.Parallel()
				helmChartPath := filepath.Join("..", "..", "install", "helm", chart)
				absHelmChartPath, err := filepath.Abs(helmChartPath)
				require.NoError(t, err, "failed to get absolute path for helm chart")

				_, err = os.Stat(absHelmChartPath)
				require.NoError(t, err, "helm chart not found at %s", absHelmChartPath)

				// Build helm template command args
				// Explicitly set namespace to avoid picking up the current kubectl context's namespace
				args := []string{"template", "test-release", absHelmChartPath, "--namespace", "default"}

				// If we have custom values, write them to a temp file
				if vc.valuesYAML != "" {
					valuesFile, err := os.CreateTemp("", "values-*.yaml")
					require.NoError(t, err, "failed to create temp values file")
					defer os.Remove(valuesFile.Name())

					_, err = valuesFile.WriteString(vc.valuesYAML)
					require.NoError(t, err, "failed to write values file")
					err = valuesFile.Close()
					require.NoError(t, err, "failed to close values file")

					args = append(args, "-f", valuesFile.Name())
				}

				helmCmd := helmCommand(t, args...)
				var output bytes.Buffer
				var stderr bytes.Buffer
				helmCmd.Stdout = &output
				helmCmd.Stderr = &stderr

				err = helmCmd.Run()
				if vc.expectedError != "" {
					require.Error(t, err, "helm template should fail")
					require.Contains(t, stderr.String(), vc.expectedError)
					return
				}

				require.NoError(t, err, "helm template failed: %s", stderr.String())

				got := filterHelmObjects(output.Bytes(), vc.filterKinds)

				// Golden file path: testdata/<chart>/<values-case>.golden
				goldenDir := filepath.Join("testdata", chart)
				goldenFile := filepath.Join(goldenDir, vc.name+".golden")

				absGoldenFile, err := filepath.Abs(goldenFile)
				require.NoError(t, err, "failed to get absolute path for golden file")

				refreshGolden := strings.ToLower(os.Getenv("REFRESH_GOLDEN"))
				if refreshGolden == "true" || refreshGolden == "1" {
					t.Log("REFRESH_GOLDEN is set, writing golden file", absGoldenFile)
					err = os.MkdirAll(goldenDir, 0o755)
					require.NoError(t, err, "failed to create testdata directory")

					err = os.WriteFile(absGoldenFile, got, 0o644) //nolint:gosec // G306: Golden test file can be readable
					require.NoError(t, err, "failed to write golden file")
					return
				}

				want, err := os.ReadFile(absGoldenFile)
				require.NoError(t, err, "failed to read golden file %s; run with REFRESH_GOLDEN=true to generate", absGoldenFile)

				want = bytes.ReplaceAll(want, []byte("\r\n"), []byte("\n"))
				diff := cmp.Diff(string(want), string(got))
				if diff != "" {
					t.Errorf("helm template output differs from golden file (-want +got):\n%s\n\nTo refresh: REFRESH_GOLDEN=true go test ./test/helm", diff)
				}
			})
		}
	}
}

func filterHelmObjects(output []byte, kinds []string) []byte {
	output = bytes.ReplaceAll(output, []byte("\r\n"), []byte("\n"))
	if len(kinds) == 0 {
		return output
	}

	included := make(map[string]struct{}, len(kinds))
	for _, kind := range kinds {
		included[kind] = struct{}{}
	}

	var filtered bytes.Buffer
	for document := range bytes.SplitSeq(output, []byte("---\n")) {
		for line := range bytes.SplitSeq(document, []byte("\n")) {
			kind, found := bytes.CutPrefix(line, []byte("kind: "))
			if !found {
				continue
			}
			if _, found := included[string(kind)]; found {
				filtered.WriteString("---\n")
				filtered.Write(document)
			}
			break
		}
	}
	return filtered.Bytes()
}

func TestScopedResourceReads(t *testing.T) {
	chart := filepath.Join("..", "..", "install", "helm", "agentgateway")
	render := func(args ...string) string {
		t.Helper()
		out, err := helmCommand(t, append([]string{"template", "test", chart, "-n", "ctrl"}, args...)...).CombinedOutput()
		require.NoError(t, err, string(out))
		return string(out)
	}
	scoped := render("--set", "discovery.resourceNamespaces={a,b,a,ctrl}", "--set", "istio.namespace=mesh")
	require.Contains(t, scoped, `value: "a,b,ctrl"`)
	require.Equal(t, 5, strings.Count(scoped, "kind: RoleBinding\n"))
	for _, doc := range strings.Split(scoped, "\n---\n") {
		if strings.Contains(doc, "kind: ClusterRole\n") && strings.Contains(doc, "name: agentgateway-ctrl\n") {
			require.NotContains(t, doc, "- secrets")
			require.NotContains(t, doc, "- configmaps")
		}
		if strings.Contains(doc, "kind: Role\n") && strings.Contains(doc, "name: agentgateway-ctrl-read\n") && !strings.Contains(doc, "kind: RoleBinding") {
			require.Contains(t, doc, "- configmaps")
			require.Equal(t, !strings.Contains(doc, `namespace: "mesh"`), strings.Contains(doc, "- secrets"))
		}
	}
	require.NotContains(t, render("--set", "discovery.resourceNamespaces[0]=a", "--set", "rbac.create=false"), "kind: Role\n")
	excluded := render("--set", "discovery.resourceNamespaces[0]=a", "--set", "discovery.excludeIstioNamespace=true")
	require.NotContains(t, excluded, `namespace: "istio-system"`)
	require.Contains(t, excluded, "AGW_DISCOVERY_EXCLUDE_ISTIO_NAMESPACE")
	included := render("--set", "discovery.resourceNamespaces[0]=a")
	require.Contains(t, included, `namespace: "istio-system"`)
}
