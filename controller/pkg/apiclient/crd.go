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
	"log/slog"
	"os"
	"strings"

	"github.com/Masterminds/semver/v3"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"sigs.k8s.io/gateway-api/pkg/consts"

	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

// Minimum Gateway API bundle versions that serve the API versions we watch.
var minimumCRDVersions = map[string]*semver.Version{
	wellknown.GRPCRouteGVR.GroupResource().String():        semver.MustParse("1.1.0"),
	wellknown.BackendTLSPolicyGVR.GroupResource().String(): semver.MustParse("1.4.0"),
	wellknown.TLSRouteGVR.GroupResource().String():         semver.MustParse("1.5.0"),
	wellknown.TCPRouteCRDName:                              semver.MustParse("1.6.0"),
	wellknown.UDPRouteCRDName:                              semver.MustParse("1.6.0"),
}

// CRDFilter selects enabled resources served by compatible CRD versions.
func CRDFilter() func(*metav1.PartialObjectMetadata) bool {
	ignored := strings.Split(os.Getenv("PILOT_IGNORE_RESOURCES"), ",")
	included := strings.Split(os.Getenv("PILOT_INCLUDE_RESOURCES"), ",")
	matches := func(name string, filters []string) bool {
		for _, filter := range filters {
			f := strings.TrimSpace(filter)
			if name == f || (strings.HasPrefix(f, "*.") && strings.HasSuffix(name, f[1:])) {
				return true
			}
		}
		return false
	}
	return func(crd *metav1.PartialObjectMetadata) bool {
		return (!matches(crd.Name, ignored) || matches(crd.Name, included)) && minimumVersionFilter(crd)
	}
}

// Only start an informer once the installed Gateway API bundle serves its required version.
func minimumVersionFilter(crd *metav1.PartialObjectMetadata) bool {
	minimum, ok := minimumCRDVersions[crd.Name]
	if !ok {
		return true
	}
	bundle := crd.Annotations[consts.BundleVersionAnnotation]
	if bundle == "v0.0.0-dev" {
		return true
	}
	version, err := semver.NewVersion(bundle)
	if err != nil {
		slog.Error("invalid Gateway API bundle version", "crd", crd.Name, "version", bundle, "error", err)
		return false
	}
	// Release candidates already serve the target release's API versions.
	release := semver.New(version.Major(), version.Minor(), version.Patch(), "", "")
	if release.LessThan(minimum) {
		slog.Warn("skipping CRD from an older Gateway API bundle", "crd", crd.Name, "version", bundle, "minimum", minimum)
		return false
	}
	return true
}
