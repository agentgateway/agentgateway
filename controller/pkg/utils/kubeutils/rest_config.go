package kubeutils

import (
	"flag"
	"fmt"
	"os"
	"os/user"
	"path/filepath"
	"strconv"

	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/clientcmd"
)

const (
	K8sClientQpsEnv     = "K8S_CLIENT_QPS"
	K8sClientQpsDefault = 50 // 10x the k8s-recommended default; agentgateway gets busy writing status updates

	K8sClientBurstEnv     = "K8S_CLIENT_BURST"
	K8sClientBurstDefault = 100 // 10x the k8s-recommended default; agentgateway gets busy writing status updates
)

// GetRestConfig prefers explicit kubeconfig settings, then in-cluster credentials,
// then the default kubeconfig. The controller relies on API priority and fairness.
func GetRestConfig(kubeContext string) (*rest.Config, error) {
	rules := clientcmd.NewDefaultClientConfigLoadingRules()
	if f := flag.Lookup("kubeconfig"); f != nil {
		rules.ExplicitPath = f.Value.String()
	}
	if rules.ExplicitPath == "" && os.Getenv(clientcmd.RecommendedConfigPathEnvVar) == "" {
		if cfg, err := rest.InClusterConfig(); err == nil {
			cfg.QPS = -1
			return cfg, nil
		}
	}
	if _, ok := os.LookupEnv("HOME"); !ok && rules.ExplicitPath == "" {
		u, err := user.Current()
		if err != nil {
			return nil, fmt.Errorf("could not get current user: %w", err)
		}
		rules.Precedence = append(rules.Precedence, filepath.Join(u.HomeDir, clientcmd.RecommendedHomeDir, clientcmd.RecommendedFileName))
	}

	cfg, err := clientcmd.NewNonInteractiveDeferredLoadingClientConfig(rules,
		&clientcmd.ConfigOverrides{CurrentContext: kubeContext}).ClientConfig()
	if err != nil {
		return nil, err
	}
	if cfg.QPS == 0 {
		cfg.QPS = -1
	}
	return cfg, nil
}

// GetRestConfigWithKubeContext applies the configured client QPS and burst limits.
func GetRestConfigWithKubeContext(kubeContext string) (*rest.Config, error) {
	restConfig, err := GetRestConfig(kubeContext)
	if err != nil {
		return nil, err
	}

	if err = setClientQpsOrError(restConfig); err != nil {
		return nil, err
	}
	if err = setClientBurstOrError(restConfig); err != nil {
		return nil, err
	}

	return restConfig, nil
}

func setClientQpsOrError(restConfig *rest.Config) error {
	restConfig.QPS = K8sClientQpsDefault
	clientQpsOverride := os.Getenv(K8sClientQpsEnv)
	if clientQpsOverride == "" {
		return nil
	}

	qps, err := strconv.ParseFloat(clientQpsOverride, 32)
	if err != nil {
		return err
	}

	restConfig.QPS = float32(qps)
	return nil
}

func setClientBurstOrError(restConfig *rest.Config) error {
	restConfig.Burst = K8sClientBurstDefault
	clientBurstOverride := os.Getenv(K8sClientBurstEnv)
	if clientBurstOverride == "" {
		return nil
	}

	burst, err := strconv.Atoi(clientBurstOverride)
	if err != nil {
		return err
	}
	restConfig.Burst = burst
	return nil
}
