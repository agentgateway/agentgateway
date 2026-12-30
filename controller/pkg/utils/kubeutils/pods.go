package kubeutils

import (
	"context"

	"github.com/agentgateway/krt/kube"
	appsv1 "k8s.io/api/apps/v1"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/fields"
	"k8s.io/apimachinery/pkg/labels"
)

// GetReadyPodsForDeployment gets all pods backing a deployment that are running and ready
// This function should be preferred over GetPodsForDeployment
func GetReadyPodsForDeployment(
	ctx context.Context,
	kubeClient kube.ClientGetter,
	deploy metav1.ObjectMeta,
) ([]string, error) {
	// This predicate will return true if and only if the pod is ready
	readyPodPredicate := func(pod corev1.Pod) bool {
		for _, condition := range pod.Status.Conditions {
			if condition.Type == corev1.PodReady {
				return true
			}
		}
		return false
	}

	return GetPodsForDeploymentWithPredicate(ctx, kubeClient, deploy, readyPodPredicate)
}

// GetPodsForDeploymentWithPredicate gets all pods backing a deployment that are running and satisfy the predicate function
func GetPodsForDeploymentWithPredicate(
	ctx context.Context,
	kubeClient kube.ClientGetter,
	deploy metav1.ObjectMeta,
	predicate func(pod corev1.Pod) bool,
) ([]string, error) {
	deployments := kube.GetClient[*appsv1.Deployment, *appsv1.DeploymentList](kubeClient, deploy.GetNamespace())
	deployment, err := deployments.Get(ctx, deploy.GetName(), metav1.GetOptions{})
	if err != nil {
		return nil, err
	}
	matchLabels := deployment.Spec.Selector.MatchLabels
	listOptions := metav1.ListOptions{
		LabelSelector: labels.SelectorFromSet(matchLabels).String(),
		FieldSelector: fields.Set{"status.phase": "Running"}.AsSelector().String(),
	}

	pods := kube.GetClient[*corev1.Pod, *corev1.PodList](kubeClient, deploy.GetNamespace())
	podList, err := pods.List(ctx, listOptions)
	if err != nil {
		return nil, err
	}

	podNames := make([]string, 0, len(podList.Items))
	for _, pod := range podList.Items {
		if predicate(pod) {
			podNames = append(podNames, pod.Name)
		}
	}

	return podNames, nil
}
