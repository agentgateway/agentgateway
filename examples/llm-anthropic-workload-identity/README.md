## Anthropic Workload Identity Federation

This example authenticates agentgateway to the Claude API without a static `sk-ant-...` API key.
It uses [Anthropic Workload Identity Federation](https://platform.claude.com/docs/en/manage-claude/workload-identity-federation).

agentgateway reads an OIDC identity token (a JWT) issued to its own workload, such as a Kubernetes projected service-account token.
It exchanges that token at `https://api.anthropic.com/v1/oauth/token` for a short-lived `sk-ant-oat01-...` access token, and sends the access token as `Authorization: Bearer`.
All requests with the same settings share one access token. agentgateway refreshes it from 120 seconds before expiry, and stops using it 30 seconds before expiry, as the Anthropic SDKs do.

### Before you start

In the Claude Console, open [Workload identity](https://platform.claude.com/keys/workload-identity) and select **Connect workload**.
The wizard creates a federation issuer for your identity provider, a service account, and a federation rule.
Note these IDs:

- the federation rule ID (`fdrl_...`)
- the service account ID (`svac_...`)
- your organization ID
- a workspace ID (`wrkspc_...`), if the rule applies to more than one workspace

### Running the example (standalone)

Put a fresh identity token in `/var/run/secrets/anthropic.com/token`, fill in the IDs in `config.yaml`, then run:

```bash
cargo run -- -f examples/llm-anthropic-workload-identity/config.yaml
```

```bash
curl -s http://localhost:4000/v1/messages \
  -H "content-type: application/json" \
  -d '{"model": "claude-opus-5-5", "max_tokens": 256, "messages": [{"role": "user", "content": "Hello"}]}'
```

`tokenEndpoint` can point the exchange at another URL, for example a test server. It is only available in standalone configuration.

### Running the example (Kubernetes)

`kubernetes.yaml` mounts a projected service-account token with the audience `https://api.anthropic.com` into the proxy pod, using `AgentgatewayParameters`.
It then configures an `AgentgatewayModel` that uses the token.
Register the cluster's service-account issuer as a federation issuer, and match the rule on the proxy's service account, for example `system:serviceaccount:agentgateway-system:anthropic`.

The same `anthropicWorkloadIdentity` settings are accepted in the `auth` of an `AgentgatewayPolicy` or an `AgentgatewayBackend`.
On Kubernetes, the proxy only reads `identityTokenFile` if the proxy's `config.fileAccess` setting allows the path.
Restrict `fileAccess.allow` to the token directory, so that a policy cannot point `identityTokenFile` at another file in the pod.

### Things to know

- **Identity tokens are single-use.** By default, Anthropic rejects an identity token with a `jti` claim that was already exchanged (`jti_reused`).
  agentgateway reads the file again on every exchange, so the file must hold a new token before each refresh.
  On Kubernetes, the kubelet rotates a projected token at 80% of `expirationSeconds`. Keep `expirationSeconds` short (the example uses 600).
- **One token file per exchange setting.** Two configurations that share a token file but use different rules or service accounts each exchange the same token, and the second exchange fails with `jti_reused`.
- **Restarts.** Configuration reloads keep the cached access token. A proxy process that restarts in the same pod reads a token it already exchanged, so it fails until the kubelet rotates the file.
- **Errors.** If Anthropic rejects the exchange (a 4xx status), the request fails with `500`. If the token endpoint is unavailable, it fails with `502`.
  The proxy logs the token endpoint's response.
