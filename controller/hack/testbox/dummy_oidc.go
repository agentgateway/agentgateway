package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/subtle"
	"net/http"
	"time"

	"github.com/go-jose/go-jose/v4"
	"github.com/golang-jwt/jwt/v5"
)

// Minimal OIDC provider for the OIDC e2e tests. The authorization step is skipped: tests read the
// nonce from the gateway's authorization redirect and pass it back as the code, so the token
// endpoint can stay stateless and still return an id_token bound to that login.
const (
	// Served on the plaintext port, so the discovery document at
	// <issuer>/.well-known/openid-configuration is reachable without TLS configuration.
	oidcIssuer   = "http://dummy-idp.default:8088/oidc"
	oidcClientID = "agentgateway-oidc-e2e"
	// nolint: gosec // Test code only
	oidcClientSecret = "oidc-e2e-secret"
	oidcKeyID        = "oidc-e2e"
	oidcSubject      = "user@agentgateway.dev"

	// A second client that authenticates with a private_key_jwt client assertion (RFC 7523).
	// The matching private key is in test/e2e/testdata/oidc/private-key-jwt.yaml.
	oidcPrivateKeyJWTClientID  = "agentgateway-oidc-e2e-private-key-jwt"
	oidcPrivateKeyJWTPublicKey = `-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAESOIS/7qfAX3svGhkrQlnZSmfg+IE
3tMyU/fgTKiZWKWL70ojE3zP+4/4y8m0gTtDemWXfOUMRvZ4TwbuthSDmQ==
-----END PUBLIC KEY-----`
	// nolint: gosec // Not a credential: the RFC 7523 client assertion type.
	clientAssertionTypeJWTBearer = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
)

func registerOIDC(mux *http.ServeMux) error {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return err
	}
	assertionKey, err := jwt.ParseECPublicKeyFromPEM([]byte(oidcPrivateKeyJWTPublicKey))
	if err != nil {
		return err
	}
	jwks := jose.JSONWebKeySet{Keys: []jose.JSONWebKey{{
		Key:       &key.PublicKey,
		KeyID:     oidcKeyID,
		Algorithm: string(jose.ES256),
		Use:       "sig",
	}}}

	mux.HandleFunc("GET /oidc/.well-known/openid-configuration", func(w http.ResponseWriter, r *http.Request) {
		sendJSONResponse(w, r, map[string]any{
			"issuer":                                oidcIssuer,
			"authorization_endpoint":                oidcIssuer + "/authorize",
			"token_endpoint":                        oidcIssuer + "/token",
			"jwks_uri":                              oidcIssuer + "/keys",
			"token_endpoint_auth_methods_supported": []string{"client_secret_basic", "private_key_jwt"},
		}, http.StatusOK)
	})
	mux.HandleFunc("GET /oidc/keys", func(w http.ResponseWriter, r *http.Request) {
		sendJSONResponse(w, r, jwks, http.StatusOK)
	})
	mux.HandleFunc("POST /oidc/token", func(w http.ResponseWriter, r *http.Request) {
		if err := r.ParseForm(); err != nil {
			sendJSONResponse(w, r, map[string]string{"error": "invalid_request"}, http.StatusBadRequest)
			return
		}
		clientID, ok := authenticateOIDCClient(r, assertionKey)
		if !ok {
			sendJSONResponse(w, r, map[string]string{"error": "invalid_client"}, http.StatusUnauthorized)
			return
		}
		nonce := r.PostForm.Get("code")
		if r.PostForm.Get("grant_type") != "authorization_code" || nonce == "" || r.PostForm.Get("code_verifier") == "" {
			sendJSONResponse(w, r, map[string]string{"error": "invalid_grant"}, http.StatusBadRequest)
			return
		}
		now := time.Now()
		token := jwt.NewWithClaims(jwt.SigningMethodES256, jwt.MapClaims{
			"iss":   oidcIssuer,
			"aud":   clientID,
			"sub":   oidcSubject,
			"nonce": nonce,
			"iat":   now.Unix(),
			"exp":   now.Add(time.Hour).Unix(),
		})
		token.Header["kid"] = oidcKeyID
		idToken, err := token.SignedString(key)
		if err != nil {
			sendJSONResponse(w, r, map[string]string{"error": "server_error"}, http.StatusInternalServerError)
			return
		}
		// nolint: gosec // Test code only
		sendJSONResponse(w, r, map[string]any{
			"access_token": "oidc-access-token",
			"token_type":   "Bearer",
			"expires_in":   3600,
			"id_token":     idToken,
		}, http.StatusOK)
	})
	return nil
}

// authenticateOIDCClient checks the token request's client authentication and returns the
// authenticated client ID: client_secret_basic for oidcClientID, or a private_key_jwt client
// assertion for oidcPrivateKeyJWTClientID.
func authenticateOIDCClient(r *http.Request, assertionKey *ecdsa.PublicKey) (string, bool) {
	if assertion := r.PostForm.Get("client_assertion"); assertion != "" {
		if r.PostForm.Get("client_assertion_type") != clientAssertionTypeJWTBearer ||
			r.PostForm.Get("client_id") != oidcPrivateKeyJWTClientID {
			return "", false
		}
		_, err := jwt.Parse(assertion, func(*jwt.Token) (any, error) { return assertionKey, nil },
			jwt.WithValidMethods([]string{jwt.SigningMethodES256.Alg()}),
			jwt.WithIssuer(oidcPrivateKeyJWTClientID),
			jwt.WithSubject(oidcPrivateKeyJWTClientID),
			jwt.WithAudience(oidcIssuer+"/token"),
			jwt.WithExpirationRequired(),
		)
		return oidcPrivateKeyJWTClientID, err == nil
	}
	clientID, clientSecret, _ := r.BasicAuth()
	if clientID != oidcClientID || subtle.ConstantTimeCompare([]byte(clientSecret), []byte(oidcClientSecret)) != 1 {
		return "", false
	}
	return oidcClientID, true
}
