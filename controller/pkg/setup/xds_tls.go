package setup

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/ed25519"
	"crypto/elliptic"
	"crypto/fips140"
	"crypto/rand"
	"crypto/rsa"
	"crypto/subtle"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"fmt"
	"log/slog"
	"math"
	"math/big"
	"net"
	"sync"
	"time"

	"istio.io/istio/pkg/kube/controllers"
	"istio.io/istio/pkg/kube/kclient"
	"istio.io/istio/pkg/kube/kubetypes"
	corev1 "k8s.io/api/core/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/fields"
	"k8s.io/apimachinery/pkg/types"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
	"github.com/agentgateway/agentgateway/controller/pkg/metrics"
)

const (
	xdsCACertKey = "ca.crt"
	xdsCAKeyKey  = "ca.key"
	xdsCertKey   = "tls.crt"
	xdsKeyKey    = "tls.key"

	xdsCACertLifetime      = 10 * 365 * 24 * time.Hour
	xdsLeafCertLifetime    = 24 * time.Hour
	xdsLeafCertRenewBefore = 12 * time.Hour

	// xdsLeafCertWarnBefore is the remaining-lifetime threshold at which a
	// warning log is emitted. It is intentionally shorter than the renewal
	// window so the warning only fires when rotation has fallen behind
	// schedule — most useful for externally-provided certificates where the
	// operator is responsible for rotation.
	xdsLeafCertWarnBefore = 6 * time.Hour
)

var (
	xdsCertExpiry = metrics.NewGauge(metrics.GaugeOpts{
		Subsystem: xdsSubsystem,
		Name:      "cert_expiry_seconds",
		Help:      "Expiry timestamp (Unix seconds) of the current xDS serving certificate",
	}, nil)

	xdsCertRotationTotal = metrics.NewCounter(metrics.CounterOpts{
		Subsystem: xdsSubsystem,
		Name:      "cert_rotation_total",
		Help:      "Total number of successful xDS certificate rotations",
	}, nil)

	xdsCertRotationErrors = metrics.NewCounter(metrics.CounterOpts{
		Subsystem: xdsSubsystem,
		Name:      "cert_rotation_errors_total",
		Help:      "Total number of failed xDS certificate rotations",
	}, nil)
)

type xdsTLSMaterial struct {
	mu          sync.RWMutex
	currentCert *tls.Certificate
	callback    func(tls.Certificate)
}

func setupXdsTLSMaterial(ctx context.Context, cli apiclient.Client, namespace, name string, hosts []string) (*xdsTLSMaterial, error) {
	material := &xdsTLSMaterial{}
	s := &xdsTLSMaterialSyncer{
		ctx:       ctx,
		cli:       cli,
		namespace: namespace,
		name:      name,
		hosts:     hosts,
		material:  material,
	}
	s.queue = controllers.NewQueue("XdsTLSMaterialController", controllers.WithReconciler(s.reconcile), controllers.WithMaxAttempts(math.MaxInt))
	secret, err := ensureXdsSecret(ctx, cli, namespace, name)
	if err != nil {
		return nil, err
	}
	if err := s.refreshSecret(secret, true); err != nil {
		return nil, err
	}
	inf := kclient.NewFiltered[*corev1.Secret](cli, kubetypes.Filter{
		FieldSelector: fields.OneTermEqualSelector("metadata.name", name).String(),
		Namespace:     namespace,
	})
	s.secrets = inf

	handler := controllers.TypedObjectHandler[*corev1.Secret](func(o *corev1.Secret) {
		s.queue.AddObject(o)
	})
	inf.AddEventHandler(handler)
	inf.Start(ctx.Done())
	if !cli.WaitForCacheSync("xDS TLS Secret", ctx.Done(), inf.HasSynced) {
		s.queue.ShutDownEarly()
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		return nil, fmt.Errorf("failed to sync xDS TLS secret informer")
	}
	go s.queue.Run(ctx.Done())
	return material, nil
}

type xdsTLSMaterialSyncer struct {
	ctx       context.Context
	cli       apiclient.Client
	namespace string
	name      string
	hosts     []string
	material  *xdsTLSMaterial
	secrets   kclient.Client[*corev1.Secret]
	queue     controllers.Queue

	lastRV       string
	cancelRenew  context.CancelFunc
	renewalTimer *time.Timer
}

func (s *xdsTLSMaterialSyncer) reconcile(req types.NamespacedName) error {
	if req.Namespace != s.namespace || req.Name != s.name {
		return nil
	}
	secret := s.secrets.Get(s.name, s.namespace)
	if secret == nil {
		var err error
		secret, err = ensureXdsSecret(s.ctx, s.cli, s.namespace, s.name)
		if err != nil {
			return err
		}
	}
	return s.refreshSecret(secret, false)
}

func (s *xdsTLSMaterialSyncer) refreshSecret(secret *corev1.Secret, force bool) error {
	if !force && !s.material.shouldRefresh(secret, s.lastRV) {
		// The monotonic timer can fire before the renewal window if the wall clock moved back.
		cert, err := s.material.GetCertificate(nil)
		if err != nil {
			return err
		}
		if cert != nil {
			s.scheduleRenewal(secret, *cert)
		}
		return nil
	}
	certPEM, keyPEM, err := extractServingMaterial(secret, s.hosts)
	if err != nil {
		xdsCertRotationErrors.Inc()
		return err
	}
	cert, err := tls.X509KeyPair(certPEM, keyPEM)
	if err != nil {
		xdsCertRotationErrors.Inc()
		return err
	}
	cert.Leaf, err = parseCertificate(certPEM)
	if err != nil {
		xdsCertRotationErrors.Inc()
		return err
	}
	if err := checkFIPSRSAKeyParameters(cert.Leaf.PublicKey); err != nil {
		return fmt.Errorf("xDS serving key: %w", err)
	}
	s.material.setCertificate(cert)
	s.lastRV = secret.ResourceVersion
	s.scheduleRenewal(secret, cert)

	// Surface the current certificate's expiry via a Prometheus gauge and bump
	// the rotation counter. The counter fires on every successful refresh; for
	// auto-generated leaves this matches the rotation cadence.
	xdsCertExpiry.Set(float64(cert.Leaf.NotAfter.Unix()))
	xdsCertRotationTotal.Inc()

	// If the serving certificate is nearing expiry faster than the renewal
	// window expected, log a warning so operators can notice. This is most
	// useful for externally-provided certificates where the operator is
	// responsible for rotation; for auto-generated leaves the renewal
	// mechanism is expected to keep the remaining lifetime well above this
	// threshold.
	if time.Until(cert.Leaf.NotAfter) <= xdsLeafCertWarnBefore {
		slog.Warn("xDS serving certificate is expiring soon",
			"not_after", cert.Leaf.NotAfter.Format(time.RFC3339),
			"remaining", time.Until(cert.Leaf.NotAfter).Round(time.Second))
	} else {
		slog.Info("xDS serving certificate refreshed",
			"not_after", cert.Leaf.NotAfter.Format(time.RFC3339))
	}

	return nil
}

func (s *xdsTLSMaterialSyncer) scheduleRenewal(secret *corev1.Secret, cert tls.Certificate) {
	if s.cancelRenew != nil {
		s.cancelRenew()
		s.cancelRenew = nil
	}
	if s.renewalTimer != nil {
		s.renewalTimer.Stop()
		s.renewalTimer = nil
	}
	if !secretNeedsGeneratedLeaf(secret) || cert.Leaf == nil {
		return
	}
	renewCtx, cancel := context.WithCancel(s.ctx)
	s.cancelRenew = cancel
	delay := max(time.Until(cert.Leaf.NotAfter.Add(-xdsLeafCertRenewBefore)), 0)
	s.renewalTimer = time.AfterFunc(delay, func() {
		select {
		case <-renewCtx.Done():
			return
		default:
		}
		s.queue.Add(types.NamespacedName{Namespace: s.namespace, Name: s.name})
	})
}

func (m *xdsTLSMaterial) GetCertificate(_ *tls.ClientHelloInfo) (*tls.Certificate, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	return m.currentCert, nil
}

func (m *xdsTLSMaterial) RegisterCallback(callback func(tls.Certificate)) {
	if m == nil { // as this fulfills CertificateWatcher via pointers it is possible and even probable that this might be hit given a higher order nil versus typed nil check
		return
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.currentCert != nil {
		callback(*m.currentCert)
	}
	m.callback = callback
}

func (m *xdsTLSMaterial) setCertificate(cert tls.Certificate) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.currentCert = &cert
	if m.callback != nil {
		m.callback(cert)
	}
}

func (m *xdsTLSMaterial) shouldRefresh(secret *corev1.Secret, lastRV string) bool {
	if secret.ResourceVersion != lastRV {
		return true
	}
	if !secretNeedsGeneratedLeaf(secret) {
		return false
	}
	m.mu.RLock()
	defer m.mu.RUnlock()
	if m.currentCert == nil || m.currentCert.Leaf == nil {
		return true
	}
	return time.Until(m.currentCert.Leaf.NotAfter) <= xdsLeafCertRenewBefore
}

func ensureXdsSecret(ctx context.Context, cli apiclient.Client, ns, name string) (*corev1.Secret, error) {
	secrets := cli.Kube().CoreV1().Secrets(ns)
	s, err := secrets.Get(ctx, name, metav1.GetOptions{})
	if err == nil {
		return s, nil
	}
	if !apierrors.IsNotFound(err) {
		return nil, err
	}
	caCert, caKey, err := generateCA("agw-xds-ca")
	if err != nil {
		return nil, err
	}
	toCreate := &corev1.Secret{
		Name: name, Namespace: ns,
		Type: corev1.SecretTypeOpaque,
		Data: map[string][]byte{
			xdsCACertKey: caCert,
			xdsCAKeyKey:  caKey,
		},
	}
	res, err := secrets.Create(ctx, toCreate, metav1.CreateOptions{})
	if err != nil {
		if apierrors.IsAlreadyExists(err) {
			return secrets.Get(ctx, name, metav1.GetOptions{})
		}
		return nil, err
	}
	return res, nil
}

func parseCertificate(certPEM []byte) (*x509.Certificate, error) {
	block, _ := pem.Decode(certPEM)
	if block == nil {
		return nil, fmt.Errorf("failed to parse certificate PEM")
	}
	return x509.ParseCertificate(block.Bytes)
}

func extractServingMaterial(secret *corev1.Secret, hosts []string) ([]byte, []byte, error) {
	switch {
	case len(secret.Data[xdsCACertKey]) > 0 && len(secret.Data[xdsCAKeyKey]) > 0:
		return generateLeafFromCA(secret.Data[xdsCACertKey], secret.Data[xdsCAKeyKey], hosts)
	case len(secret.Data[xdsCertKey]) > 0 || len(secret.Data[xdsKeyKey]) > 0:
		cert := secret.Data[xdsCertKey]
		key := secret.Data[xdsKeyKey]
		if len(cert) == 0 || len(key) == 0 {
			return nil, nil, fmt.Errorf("xDS secret %s/%s must include both tls.crt and tls.key", secret.Namespace, secret.Name)
		}
		if certNeedsGeneratedLeaf(cert) {
			return generateLeafFromCA(cert, key, hosts)
		}
		if len(secret.Data[xdsCACertKey]) == 0 {
			return nil, nil, fmt.Errorf("xDS secret %s/%s with serving tls.crt/tls.key must include ca.crt", secret.Namespace, secret.Name)
		}
		return cert, key, nil
	default:
		return nil, nil, fmt.Errorf("xDS secret %s/%s must contain either ca.crt/ca.key, CA tls.crt/tls.key, or serving tls.crt/tls.key/ca.crt", secret.Namespace, secret.Name)
	}
}

func secretNeedsGeneratedLeaf(secret *corev1.Secret) bool {
	return len(secret.Data[xdsCAKeyKey]) > 0 || certNeedsGeneratedLeaf(secret.Data[xdsCertKey])
}

func certNeedsGeneratedLeaf(certPEM []byte) bool {
	cert, err := parseCertificate(certPEM)
	return err == nil && isSigningCA(cert)
}

func isSigningCA(cert *x509.Certificate) bool {
	return cert.IsCA && cert.KeyUsage&x509.KeyUsageCertSign != 0
}

func generateCA(commonName string) ([]byte, []byte, error) {
	priv, err := ecdsa.GenerateKey(elliptic.P384(), rand.Reader)
	if err != nil {
		return nil, nil, err
	}
	serial, err := rand.Int(rand.Reader, big.NewInt(1<<62))
	if err != nil {
		return nil, nil, err
	}
	tpl := &x509.Certificate{
		SerialNumber: serial,
		Subject: pkix.Name{
			CommonName: commonName,
		},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(xdsCACertLifetime),
		IsCA:                  true,
		KeyUsage:              x509.KeyUsageCertSign | x509.KeyUsageCRLSign,
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tpl, tpl, &priv.PublicKey, priv)
	if err != nil {
		return nil, nil, err
	}
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyDER, err := x509.MarshalPKCS8PrivateKey(priv)
	if err != nil {
		return nil, nil, err
	}
	keyPEM := pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER})
	return certPEM, keyPEM, nil
}

func generateLeafFromCA(caPEM, caKeyPEM []byte, hosts []string) ([]byte, []byte, error) {
	caBlock, _ := pem.Decode(caPEM)
	if caBlock == nil {
		return nil, nil, fmt.Errorf("failed to parse CA certificate PEM")
	}
	caCert, err := x509.ParseCertificate(caBlock.Bytes)
	if err != nil {
		return nil, nil, err
	}
	if !isSigningCA(caCert) {
		return nil, nil, fmt.Errorf("CA certificate is not allowed to sign certificates")
	}
	caKey, err := parsePrivateKey(caKeyPEM)
	if err != nil {
		return nil, nil, err
	}
	if !publicKeysEqual(caCert.PublicKey, caKey.Public()) {
		return nil, nil, fmt.Errorf("CA certificate and key do not match")
	}
	if err := checkFIPSRSAKeyParameters(caKey.Public()); err != nil {
		return nil, nil, fmt.Errorf("xDS CA key: %w", err)
	}
	leafKey, err := ecdsa.GenerateKey(elliptic.P384(), rand.Reader)
	if err != nil {
		return nil, nil, err
	}
	serial, _ := rand.Int(rand.Reader, big.NewInt(1<<62))
	tpl := &x509.Certificate{
		SerialNumber: serial,
		Subject:      pkix.Name{CommonName: "agw-xds-server"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(xdsLeafCertLifetime),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	for _, host := range hosts {
		if host == "" {
			continue
		}
		if ip := net.ParseIP(host); ip != nil {
			tpl.IPAddresses = append(tpl.IPAddresses, ip)
			continue
		}
		tpl.DNSNames = append(tpl.DNSNames, host)
	}
	der, err := x509.CreateCertificate(rand.Reader, tpl, caCert, &leafKey.PublicKey, caKey)
	if err != nil {
		return nil, nil, err
	}
	keyPEM, err := encodePrivateKey(leafKey)
	if err != nil {
		return nil, nil, err
	}
	return pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}), keyPEM, nil
}

// checkFIPSRSAKeyParameters validates the RSA modulus and public exponent of
// keys the controller uses to sign or serve xDS TLS material. It does not
// validate non-RSA keys, certificate chains, or peer certificates. The fips140=on
// setting restricts TLS algorithms but, unlike fips140=only, does not enforce
// RSA key parameters itself. Keep standard builds backward compatible.
func checkFIPSRSAKeyParameters(key crypto.PublicKey) error {
	if !fips140.Enabled() {
		return nil
	}
	rsaKey, ok := key.(*rsa.PublicKey)
	if !ok {
		return nil
	}
	bits := rsaKey.N.BitLen()
	if bits < 2048 {
		return fmt.Errorf("RSA modulus is %d bits; FIPS mode requires at least 2048 bits", bits)
	}
	if bits%2 != 0 {
		return fmt.Errorf("RSA modulus is %d bits; FIPS mode requires an even modulus size", bits)
	}
	if rsaKey.E <= 1<<16 {
		return fmt.Errorf("RSA public exponent is %d; FIPS mode requires an exponent greater than 2^16", rsaKey.E)
	}
	return nil
}

func parsePrivateKey(keyPEM []byte) (crypto.Signer, error) {
	keyBlock, _ := pem.Decode(keyPEM)
	if keyBlock == nil {
		return nil, fmt.Errorf("failed to parse private key PEM")
	}
	if key, err := x509.ParsePKCS8PrivateKey(keyBlock.Bytes); err == nil {
		return asSigner(key)
	}
	if key, err := x509.ParsePKCS1PrivateKey(keyBlock.Bytes); err == nil {
		return key, nil
	}
	if key, err := x509.ParseECPrivateKey(keyBlock.Bytes); err == nil {
		return key, nil
	}
	return nil, fmt.Errorf("failed to parse private key")
}

func asSigner(key any) (crypto.Signer, error) {
	switch k := key.(type) {
	case *rsa.PrivateKey:
		return k, nil
	case *ecdsa.PrivateKey:
		return k, nil
	case ed25519.PrivateKey:
		return k, nil
	case crypto.Signer:
		return k, nil
	default:
		return nil, fmt.Errorf("unsupported private key type %T", key)
	}
}

func publicKeysEqual(a, b any) bool {
	aDER, err := x509.MarshalPKIXPublicKey(a)
	if err != nil {
		return false
	}
	bDER, err := x509.MarshalPKIXPublicKey(b)
	if err != nil {
		return false
	}
	return subtle.ConstantTimeCompare(aDER, bDER) == 1
}

func encodePrivateKey(key any) ([]byte, error) {
	keyDER, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		return nil, err
	}
	return pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER}),
		nil
}
