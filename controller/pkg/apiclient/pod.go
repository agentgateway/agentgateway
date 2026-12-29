// Copyright Istio Authors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

package apiclient

import (
	"istio.io/api/annotation"
	corev1 "k8s.io/api/core/v1"
)

// StripPodUnusedFields retains only pod fields needed for workload discovery.
func StripPodUnusedFields(obj any) (any, error) {
	pod, ok := obj.(*corev1.Pod)
	if !ok || pod == nil {
		return obj, nil
	}
	pod.ManagedFields = nil
	delete(pod.Annotations, annotation.ProxyOverrides.Name)
	spec := pod.Spec
	pod.Spec = corev1.PodSpec{
		ServiceAccountName: spec.ServiceAccountName,
		NodeName:           spec.NodeName,
		HostNetwork:        spec.HostNetwork,
		Hostname:           spec.Hostname,
		Subdomain:          spec.Subdomain,
	}
	for _, c := range spec.Containers {
		if len(c.Ports) > 0 {
			pod.Spec.Containers = append(pod.Spec.Containers, corev1.Container{Ports: c.Ports})
		}
	}
	// Native sidecars also expose inbound ports.
	for _, c := range spec.InitContainers {
		if c.RestartPolicy != nil && *c.RestartPolicy == corev1.ContainerRestartPolicyAlways && len(c.Ports) > 0 {
			pod.Spec.InitContainers = append(pod.Spec.InitContainers, corev1.Container{Ports: c.Ports, RestartPolicy: c.RestartPolicy})
		}
	}
	pod.Status.InitContainerStatuses = nil
	pod.Status.ContainerStatuses = nil
	return pod, nil
}
