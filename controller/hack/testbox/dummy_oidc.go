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
)

func registerOIDC(mux *http.ServeMux) error {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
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
			"token_endpoint_auth_methods_supported": []string{"client_secret_basic"},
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
		clientID, clientSecret, _ := r.BasicAuth()
		if clientID != oidcClientID || subtle.ConstantTimeCompare([]byte(clientSecret), []byte(oidcClientSecret)) != 1 {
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
			"aud":   oidcClientID,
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
