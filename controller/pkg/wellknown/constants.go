package wellknown

const (
	// AccessKey is the key name for in the secret data for the access key id.
	AccessKey = "accessKey"
	// SessionToken is the key name for in the secret data for the session token.
	SessionToken = "sessionToken"
	// SecretKey is the key name for in the secret data for the secret access key.
	SecretKey = "secretKey"
	// ClientID is the key name for in the secret data for the client id.
	ClientID = "clientID"
	// TenantID is the key name for in the secret data for the tenant id.
	TenantID = "tenantID"
	// ClientSecret is the key name for in the secret data for the client secret.
	ClientSecret = "clientSecret"
	// SigningKey is the key name in secret data for PEM-encoded signing keys.
	SigningKey = "signingKey"
	// ActorToken is the key name in secret data for an OAuth token exchange actor token.
	ActorToken = "actorToken"
	// Certificate is the key name in secret data for PEM-encoded certificates.
	Certificate = "certificate"
	// GCPCredentialsJSON is the key name for GCP ADC-compatible credential JSON.
	GCPCredentialsJSON = "credentials.json"
	// Authorization is the key name in secret data for the Authorization value,
	// used as the default secret key across backendAuth mechanisms.
	Authorization = "Authorization"
)
