package jwks

import (
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"time"

	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/remotehttp"
)

// JwksCache stores fetched JWKS keysets by request key.
type JwksCache struct {
	l       sync.RWMutex
	keysets map[remotehttp.FetchKey]Keyset
}

func NewCache() *JwksCache {
	return &JwksCache{
		keysets: make(map[remotehttp.FetchKey]Keyset),
	}
}

func (c *JwksCache) LoadJwksFromStores(stored []Keyset) error {
	newCache := NewCache()
	errs := make([]error, 0)

	for _, keyset := range stored {
		if _, err := parseDocument(keyset.Kind, []byte(keyset.JwksJSON)); err != nil {
			errs = append(errs, err)
			continue
		}

		newCache.keysets[keyset.RequestKey] = keyset
	}

	c.l.Lock()
	c.keysets = newCache.keysets
	c.l.Unlock()
	return errors.Join(errs...)
}

func (c *JwksCache) GetJwks(requestKey remotehttp.FetchKey) (Keyset, bool) {
	c.l.RLock()
	defer c.l.RUnlock()

	keyset, ok := c.keysets[requestKey]
	return keyset, ok
}

func buildKeyset(source JwksSource, document string) Keyset {
	return Keyset{
		RequestKey: source.RequestKey,
		Kind:       source.Kind,
		URL:        source.Target.URL,
		FetchedAt:  time.Now(),
		JwksJSON:   document,
	}
}

// parseDocument validates a fetched document of the given kind and returns its persisted form.
func parseDocument(kind DocumentKind, body []byte) (string, error) {
	switch kind {
	case DocumentKindJWKS:
		jwks, err := ParseKeySet(body)
		if err != nil {
			return "", fmt.Errorf("could not decode jwks: %w", err)
		}
		serialized, err := MarshalKeySet(jwks)
		if err != nil {
			return "", err
		}
		return string(serialized), nil
	case DocumentKindOIDCDiscovery:
		document, err := ParseOIDCDiscovery(body)
		if err != nil {
			return "", err
		}
		serialized, err := json.Marshal(document)
		if err != nil {
			return "", err
		}
		return string(serialized), nil
	default:
		return "", fmt.Errorf("unknown document kind %q", kind)
	}
}

func (c *JwksCache) putKeyset(keyset Keyset) {
	c.l.Lock()
	defer c.l.Unlock()
	c.keysets[keyset.RequestKey] = keyset
}

func (c *JwksCache) deleteJwks(requestKey remotehttp.FetchKey) bool {
	c.l.Lock()
	defer c.l.Unlock()
	_, existed := c.keysets[requestKey]
	delete(c.keysets, requestKey)
	return existed
}

func (c *JwksCache) Keys() []remotehttp.FetchKey {
	c.l.Lock()
	defer c.l.Unlock()
	keys := make([]remotehttp.FetchKey, 0, len(c.keysets))
	for k := range c.keysets {
		keys = append(keys, k)
	}
	return keys
}
