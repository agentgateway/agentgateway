package jwks

import (
	"crypto/sha256"
	"crypto/tls"
	"encoding/hex"
	"encoding/json"
	"time"

	apiequality "k8s.io/apimachinery/pkg/api/equality"

	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
)

// DocumentKind is the type of a fetched remote document. The zero value is a JWKS, so documents
// persisted without a kind are JWKS.
type DocumentKind string

const (
	// DocumentKindJWKS is empty for backwards compatibility: ConfigMaps persisted before document
	// kinds existed have no kind and hold a JWKS.
	DocumentKindJWKS          DocumentKind = ""
	DocumentKindOIDCDiscovery DocumentKind = "OIDCDiscovery"
)

// requestKey identifies fetching target as a document of kind. JWKS use the target key as is, so
// their persisted ConfigMap names do not depend on the kind.
func requestKey(kind DocumentKind, target remotehttp.FetchKey) remotehttp.FetchKey {
	if kind == DocumentKindJWKS {
		return target
	}
	sum := sha256.Sum256([]byte(string(kind) + "\x00" + string(target)))
	return remotehttp.FetchKey(hex.EncodeToString(sum[:]))
}

type Keyset struct {
	RequestKey remotehttp.FetchKey `json:"requestKey"`
	Kind       DocumentKind        `json:"kind,omitempty"`
	URL        string              `json:"url"`
	FetchedAt  time.Time           `json:"fetchedAt"`
	// The fetched document, which is a JWKS unless Kind says otherwise.
	JwksJSON string `json:"jwks"`
}

// JwksSource is a per-owner JWKS request before KRT collapses equivalent
// sources onto a shared request key.
type JwksSource struct {
	OwnerKey   OwnerKey
	RequestKey remotehttp.FetchKey
	Kind       DocumentKind
	Target     remotehttp.FetchTarget
	// +noKrtEquals
	TLSConfig *tls.Config
	// +noKrtEquals
	ProxyTLSConfig *tls.Config
	TTL            time.Duration
}

func (s JwksSource) ResourceName() string {
	return s.OwnerKey.String()
}

func (s JwksSource) Equals(other JwksSource) bool {
	return s.OwnerKey == other.OwnerKey &&
		s.RequestKey == other.RequestKey &&
		s.Kind == other.Kind &&
		apiequality.Semantic.DeepEqual(s.Target, other.Target) &&
		s.TTL == other.TTL
}

func (s JwksSource) MarshalJSON() ([]byte, error) {
	type jsonJwksSource struct {
		OwnerKey          OwnerKey               `json:"ownerKey"`
		RequestKey        remotehttp.FetchKey    `json:"requestKey"`
		Kind              DocumentKind           `json:"kind,omitempty"`
		Target            remotehttp.FetchTarget `json:"target"`
		HasTLSConfig      bool                   `json:"hasTLSConfig"`
		HasProxyTLSConfig bool                   `json:"hasProxyTLSConfig"`
		TTL               time.Duration          `json:"ttl"`
	}

	return json.Marshal(jsonJwksSource{
		OwnerKey:          s.OwnerKey,
		RequestKey:        s.RequestKey,
		Kind:              s.Kind,
		Target:            s.Target,
		HasTLSConfig:      s.TLSConfig != nil,      // the underlying tls.Config is not serializable, so we will just indicate its presence
		HasProxyTLSConfig: s.ProxyTLSConfig != nil, // the underlying tls.Config is not serializable, so we will just indicate its presence
		TTL:               s.TTL,
	})
}

// SharedJwksRequest is the canonical JWKS request produced by KRT for a shared
// fetch key. It is the unit the runtime Fetcher and persistence layer watch.
type SharedJwksRequest struct {
	RequestKey remotehttp.FetchKey
	Kind       DocumentKind
	Target     remotehttp.FetchTarget
	// +noKrtEquals
	TLSConfig *tls.Config
	// +noKrtEquals
	ProxyTLSConfig *tls.Config
	TTL            time.Duration
}

func (r SharedJwksRequest) ResourceName() string {
	return string(r.RequestKey)
}

func (r SharedJwksRequest) Equals(other SharedJwksRequest) bool {
	return r.RequestKey == other.RequestKey &&
		r.Kind == other.Kind &&
		apiequality.Semantic.DeepEqual(r.Target, other.Target) &&
		r.TTL == other.TTL
}

func (r SharedJwksRequest) MarshalJSON() ([]byte, error) {
	type jsonSharedJwksRequest struct {
		RequestKey        remotehttp.FetchKey    `json:"requestKey"`
		Kind              DocumentKind           `json:"kind,omitempty"`
		Target            remotehttp.FetchTarget `json:"target"`
		HasTLSConfig      bool                   `json:"hasTLSConfig"`
		HasProxyTLSConfig bool                   `json:"hasProxyTLSConfig"`
		TTL               time.Duration          `json:"ttl"`
	}

	return json.Marshal(jsonSharedJwksRequest{
		RequestKey:        r.RequestKey,
		Kind:              r.Kind,
		Target:            r.Target,
		HasTLSConfig:      r.TLSConfig != nil,      // the underlying tls.Config is not serializable, so we will just indicate its presence
		HasProxyTLSConfig: r.ProxyTLSConfig != nil, // the underlying tls.Config is not serializable, so we will just indicate its presence
		TTL:               r.TTL,
	})
}

// JwksSource returns the canonical runtime request consumed by the Fetcher.
func (r SharedJwksRequest) JwksSource() JwksSource {
	return JwksSource{
		RequestKey:     r.RequestKey,
		Kind:           r.Kind,
		Target:         r.Target,
		TLSConfig:      r.TLSConfig,
		ProxyTLSConfig: r.ProxyTLSConfig,
		TTL:            r.TTL,
	}
}
