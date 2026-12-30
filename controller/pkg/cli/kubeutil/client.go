package kubeutil

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"

	"github.com/agentgateway/krt/kube"
	appsv1 "k8s.io/api/apps/v1"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/clientcmd"
	"k8s.io/client-go/tools/portforward"
	"k8s.io/client-go/transport/spdy"
	"k8s.io/streaming/pkg/httpstream"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/pkg/cli/flag"
)

const defaultLocalAddress = "localhost"

type CLIClient interface {
	kube.ClientGetter
	RawRESTClient() rest.Interface
	AgentgatewayRequest(ctx context.Context, podName, podNamespace, method, path string, port int) ([]byte, error)
	NewPortForwarder(podName, namespace, localAddress string, localPort, podPort int) (PortForwarder, error)
}

type PortForwarder interface {
	Start() error
	Address() string
	Close()
	ErrChan() <-chan error
	WaitForStop()
}

type client struct {
	kube.Client
	restConfig *rest.Config
	http       *http.Client
}

// NewRegistry registers the Kubernetes resources used by agctl and its test clients.
func NewRegistry() *kube.Registry {
	reg := kube.NewRegistry()
	kube.Register[corev1.Pod, corev1.PodList](reg, corev1.SchemeGroupVersion.WithResource("pods"))
	kube.Register[corev1.Service, corev1.ServiceList](reg, corev1.SchemeGroupVersion.WithResource("services"))
	kube.Register[corev1.Secret, corev1.SecretList](reg, corev1.SchemeGroupVersion.WithResource("secrets"))
	kube.Register[corev1.ConfigMap, corev1.ConfigMapList](reg, corev1.SchemeGroupVersion.WithResource("configmaps"))
	kube.Register[appsv1.Deployment, appsv1.DeploymentList](reg, appsv1.SchemeGroupVersion.WithResource("deployments"))
	kube.Register[appsv1.ReplicaSet, appsv1.ReplicaSetList](reg, appsv1.SchemeGroupVersion.WithResource("replicasets"))
	kube.Register[appsv1.StatefulSet, appsv1.StatefulSetList](reg, appsv1.SchemeGroupVersion.WithResource("statefulsets"))
	kube.Register[appsv1.DaemonSet, appsv1.DaemonSetList](reg, appsv1.SchemeGroupVersion.WithResource("daemonsets"))
	kube.Register[gwv1.Gateway, gwv1.GatewayList](reg, schema.GroupVersion(gwv1.GroupVersion).WithResource("gateways"))
	reg.Scheme.AddKnownTypes(corev1.SchemeGroupVersion, &corev1.PodLogOptions{})
	return reg
}

func NewCLIClient() (CLIClient, error) {
	loadingRules := clientcmd.NewDefaultClientConfigLoadingRules()
	if kubeconfig := flag.Kubeconfig(); kubeconfig != "" {
		loadingRules.ExplicitPath = kubeconfig
	}

	restConfig, err := clientcmd.NewNonInteractiveDeferredLoadingClientConfig(loadingRules, &clientcmd.ConfigOverrides{}).ClientConfig()
	if err != nil {
		return nil, fmt.Errorf("failed to build Kubernetes client config: %w", err)
	}
	restConfig.QPS = 50
	restConfig.Burst = 100

	kubeClient, err := kube.NewClient(restConfig, NewRegistry())
	if err != nil {
		return nil, fmt.Errorf("failed to build Kubernetes client: %w", err)
	}
	return &client{Client: kubeClient, restConfig: restConfig, http: http.DefaultClient}, nil
}

func (c *client) AgentgatewayRequest(ctx context.Context, podName, podNamespace, method, path string, port int) ([]byte, error) {
	formatError := func(err error) error {
		return fmt.Errorf("failure running port forward process: %w", err)
	}

	fw, err := c.NewPortForwarder(podName, podNamespace, "", 0, port)
	if err != nil {
		return nil, err
	}
	defer fw.Close()
	started := make(chan error, 1)
	go func() { started <- fw.Start() }()
	select {
	case err := <-started:
		if err != nil {
			return nil, formatError(err)
		}
	case <-ctx.Done():
		return nil, formatError(ctx.Err())
	}

	req, err := http.NewRequestWithContext(ctx, method, fmt.Sprintf("http://%s/%s", fw.Address(), path), nil)
	if err != nil {
		return nil, formatError(err)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return nil, formatError(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("unexpected status code: %d", resp.StatusCode)
	}
	out, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, formatError(err)
	}
	return out, nil
}

func (c *client) NewPortForwarder(podName, namespace, localAddress string, localPort, podPort int) (PortForwarder, error) {
	if localAddress == "" {
		localAddress = defaultLocalAddress
	}
	return &forwarder{
		stopCh:       make(chan struct{}),
		restConfig:   c.restConfig,
		kube:         c.Client,
		podName:      podName,
		namespace:    namespace,
		localAddress: localAddress,
		localPort:    localPort,
		podPort:      podPort,
	}, nil
}

type forwarder struct {
	stopCh       chan struct{}
	restConfig   *rest.Config
	kube         kube.ClientGetter
	podName      string
	namespace    string
	localAddress string
	localPort    int
	podPort      int
	errCh        chan error
}

func (f *forwarder) Start() error {
	f.errCh = make(chan error, 1)
	readyCh := make(chan struct{}, 1)

	var fw *portforward.PortForwarder
	go func() {
		fwd, err := f.buildK8sPortForwarder(readyCh)
		if err != nil {
			f.errCh <- fmt.Errorf("building port forwarder: %w", err)
			return
		}
		fw = fwd
		if err = fw.ForwardPorts(); err != nil {
			f.errCh <- fmt.Errorf("port forward: %w", err)
			return
		}
		f.errCh <- nil
	}()

	select {
	case err := <-f.errCh:
		return fmt.Errorf("failure running port forward process: %w", err)
	case <-readyCh:
		ports, err := fw.GetPorts()
		if err != nil {
			return fmt.Errorf("failed to get ports: %w", err)
		}
		if len(ports) == 0 {
			return fmt.Errorf("got no ports")
		}
		f.localPort = int(ports[0].Local)
		return nil
	}
}

func (f *forwarder) Address() string {
	return net.JoinHostPort(f.localAddress, strconv.Itoa(f.localPort))
}

func (f *forwarder) Close() {
	select {
	case <-f.stopCh:
	default:
		close(f.stopCh)
	}
}

func (f *forwarder) ErrChan() <-chan error {
	return f.errCh
}

func (f *forwarder) WaitForStop() {
	<-f.stopCh
}

func (f *forwarder) buildK8sPortForwarder(readyCh chan struct{}) (*portforward.PortForwarder, error) {
	pod, err := kube.GetClient[*corev1.Pod, *corev1.PodList](f.kube, f.namespace).Get(context.Background(), f.podName, metav1.GetOptions{})
	if err != nil {
		return nil, fmt.Errorf("failed retrieving pod/%s in namespace %q: %w", f.podName, f.namespace, err)
	}
	if pod.Status.Phase != corev1.PodRunning {
		return nil, fmt.Errorf("pod is not running. Status=%v", pod.Status.Phase)
	}

	req := f.kube.RESTClientFor(corev1.SchemeGroupVersion).Post().Resource("pods").Namespace(f.namespace).Name(f.podName).SubResource("portforward")
	roundTripper, upgrader, err := spdy.RoundTripperFor(f.restConfig)
	if err != nil {
		return nil, fmt.Errorf("failure creating roundtripper: %w", err)
	}
	dialer := spdy.NewDialer(upgrader, &http.Client{Transport: roundTripper}, http.MethodPost, req.URL())
	tunnelingDialer, err := portforward.NewSPDYOverWebsocketDialer(req.URL(), f.restConfig)
	if err != nil {
		return nil, fmt.Errorf("failure creating websocket tunneling dialer: %w", err)
	}
	dialer = portforward.NewFallbackDialer(tunnelingDialer, dialer, func(err error) bool {
		return httpstream.IsUpgradeFailure(err) || httpstream.IsHTTPSProxyError(err)
	})

	fw, err := portforward.NewOnAddresses(
		dialer,
		[]string{f.localAddress},
		[]string{fmt.Sprintf("%d:%d", f.localPort, f.podPort)},
		f.stopCh,
		readyCh,
		io.Discard,
		os.Stderr,
	)
	if err != nil {
		return nil, fmt.Errorf("failed establishing port-forward: %w", err)
	}
	return fw, nil
}
