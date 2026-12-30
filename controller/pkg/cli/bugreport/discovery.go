package bugreport

import (
	"context"
	"encoding/json"
	"fmt"

	apidiscovery "k8s.io/api/apidiscovery/v2"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
)

// discover returns named API groups in version priority order. Core resources
// are collected separately for the namespaces included in the report.
func (c *collector) discover(ctx context.Context) []metav1.APIResourceList {
	const accept = "application/json;g=apidiscovery.k8s.io;v=v2;as=APIGroupDiscoveryList,application/json"
	rc := c.client.RawRESTClient()
	data, err := rc.Get().AbsPath("/apis").SetHeader("Accept", accept).DoRaw(ctx)
	if !c.addErr(err, "discover API groups") {
		return nil
	}
	var discovery struct {
		Items  []apidiscovery.APIGroupDiscovery `json:"items"`
		Groups []metav1.APIGroup                `json:"groups"`
	}
	if !c.addErr(json.Unmarshal(data, &discovery), "decode discovery response") {
		return nil
	}

	var lists []metav1.APIResourceList
	for _, group := range discovery.Items {
		for _, v := range group.Versions {
			gv := group.Name + "/" + v.Version
			if v.Freshness == apidiscovery.DiscoveryFreshnessStale {
				c.addErr(fmt.Errorf("stale discovery for %s", gv), "discover resources")
				continue
			}
			list := metav1.APIResourceList{GroupVersion: gv}
			for _, r := range v.Resources {
				list.APIResources = append(list.APIResources, metav1.APIResource{
					Name: r.Resource, Namespaced: r.Scope == apidiscovery.ScopeNamespace,
					Verbs: r.Verbs, Categories: r.Categories,
				})
			}
			lists = append(lists, list)
		}
	}

	// Older servers return an APIGroupList and require one request per version.
	var versions []string
	for _, group := range discovery.Groups {
		if gv := group.PreferredVersion.GroupVersion; gv != "" {
			versions = append(versions, gv)
		}
		for _, v := range group.Versions {
			if v.GroupVersion != group.PreferredVersion.GroupVersion {
				versions = append(versions, v.GroupVersion)
			}
		}
	}
	legacy := make([]metav1.APIResourceList, len(versions))
	g := c.group()
	for i, gv := range versions {
		g.Go(func() error {
			var list metav1.APIResourceList
			err := rc.Get().AbsPath("/apis", gv).Do(ctx).Into(&list)
			if c.addErr(err, "discover resources for %s", gv) {
				legacy[i] = list
			}
			return nil
		})
	}
	_ = g.Wait()
	return append(lists, legacy...)
}
