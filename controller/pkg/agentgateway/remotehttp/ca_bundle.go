package remotehttp

import (
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"fmt"

	"github.com/agentgateway/krt"
	certificatesv1 "k8s.io/api/certificates/v1"
	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	gwv1 "sigs.k8s.io/gateway-api/apis/v1"

	"github.com/agentgateway/agentgateway/controller/api/v1alpha1/agentgateway"
	"github.com/agentgateway/agentgateway/controller/pkg/agentgateway/cacert"
	"github.com/agentgateway/agentgateway/controller/pkg/ptr"
	"github.com/agentgateway/agentgateway/controller/pkg/wellknown"
)

func caBundleFromBackendTLSRefs(
	krtctx krt.HandlerContext,
	cfgmaps krt.Collection[*corev1.ConfigMap],
	secrets krt.Collection[*corev1.Secret],
	namespace string,
	refs []agentgateway.LocalCACertificateRef,
) (*x509.CertPool, string, error) {
	certPool := x509.NewCertPool()
	h := sha256.New()

	for _, ref := range refs {
		caCRT, err := cacert.Resolve(krtctx, cfgmaps, secrets, namespace, ref)
		if err != nil {
			return nil, "", err
		}
		nn := types.NamespacedName{Name: string(ref.Name), Namespace: namespace}
		if !certPool.AppendCertsFromPEM([]byte(caCRT)) {
			return nil, "", fmt.Errorf("error appending CA cert from %s %s", cacert.Kind(ref.Kind), nn)
		}
		_, _ = h.Write([]byte(cacert.Kind(ref.Kind)))
		_, _ = h.Write([]byte{0})
		_, _ = h.Write([]byte(nn.String()))
		_, _ = h.Write([]byte{0})
		_, _ = h.Write([]byte(cacert.Key(ref)))
		_, _ = h.Write([]byte{0})
		_, _ = h.Write([]byte(caCRT))
		_, _ = h.Write([]byte{0})
	}

	return certPool, hex.EncodeToString(h.Sum(nil)), nil
}

func caBundleFromGatewayRefs(
	krtctx krt.HandlerContext,
	cfgmaps krt.Collection[*corev1.ConfigMap],
	clusterTrustBundles krt.Collection[*certificatesv1.ClusterTrustBundle],
	namespace string,
	refs []gwv1.LocalObjectReference,
) (*x509.CertPool, string, error) {
	certPool := x509.NewCertPool()
	h := sha256.New()

	for _, ref := range refs {
		var source, caCRT string
		switch gk := (schema.GroupKind{Group: string(ref.Group), Kind: string(ref.Kind)}); gk {
		case wellknown.ConfigMapGVK.GroupKind():
			nn := types.NamespacedName{Name: string(ref.Name), Namespace: namespace}
			cfgmap := ptr.Flatten(krt.FetchOne(krtctx, cfgmaps, krt.FilterObjectName(nn)))
			if cfgmap == nil {
				return nil, "", fmt.Errorf("ConfigMap %s not found", nn)
			}
			var ok bool
			caCRT, ok = cfgmap.Data["ca.crt"]
			if !ok {
				return nil, "", fmt.Errorf("error extracting CA cert from ConfigMap %s: missing ca.crt", nn)
			}
			source = nn.String()
		case wellknown.ClusterTrustBundleGVK.GroupKind():
			if clusterTrustBundles == nil {
				return nil, "", fmt.Errorf("the cluster does not serve the ClusterTrustBundle API")
			}
			bundle := ptr.Flatten(krt.FetchOne(krtctx, clusterTrustBundles, krt.FilterKey(string(ref.Name))))
			if bundle == nil {
				return nil, "", fmt.Errorf("ClusterTrustBundle %s not found", ref.Name)
			}
			caCRT = bundle.Spec.TrustBundle
			source = string(ref.Name)
		default:
			return nil, "", fmt.Errorf("unsupported CA certificate reference kind %q", gk)
		}
		if !certPool.AppendCertsFromPEM([]byte(caCRT)) {
			return nil, "", fmt.Errorf("error appending CA cert from %s %s", ref.Kind, source)
		}
		_, _ = h.Write([]byte(source))
		_, _ = h.Write([]byte{0})
		_, _ = h.Write([]byte(caCRT))
		_, _ = h.Write([]byte{0})
	}

	return certPool, hex.EncodeToString(h.Sum(nil)), nil
}
