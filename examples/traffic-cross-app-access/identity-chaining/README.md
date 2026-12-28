# Identity Chaining across trust domains

Call an MCP tool in domain B with an access token from domain A. With
`backendAuth.crossAppAccess.profile: identityChaining`, Agentgateway:

1. Validates the caller's JWT and exchanges it at AS A (RFC 8693), sending AS B's identifier as
   `audience` and omitting `requested_token_type`. AS A signs a grant for AS B and returns it as
   `issued_token_type=urn:ietf:params:oauth:token-type:jwt` with `token_type=N_A`.
2. Presents the grant as `assertion` to AS B (RFC 7523). AS B verifies the grant and issues a
   Bearer access token. Agentgateway caches it and sends it to the MCP server.

[OAuth Identity and Authorization Chaining Across Domains](https://datatracker.ietf.org/doc/draft-ietf-oauth-identity-chaining/)

## Try it locally

```bash
cargo nextest run -p agentgateway --test integration identity_chaining
```

A caller with a domain A token gets `pong`. The MCP server sees only domain B's token.
The tests also verify that AS B rejects a grant issued for another audience.

## Use your own servers

Run from this directory with your own values for [`gateway.yaml`](gateway.yaml). AS B must trust AS A
and verify the grant's signature, issuer, audience, and expiry.

```bash
export AS_A_ISSUER='https://as-a.example.com'
export AS_A_AUDIENCE='mcp-gateway'
export AS_A_JWKS_URL='https://as-a.example.com/jwks'
export AS_A_TOKEN_URL='https://as-a.example.com/token'
export AS_A_CLIENT_ID='gateway-at-a'
export AS_A_CLIENT_SECRET='...'
export AS_B_ISSUER='https://as-b.example.com'
export AS_B_TOKEN_URL='https://as-b.example.com/token'
export AS_B_CLIENT_ID='gateway-at-b'
export AS_B_CLIENT_SECRET='...'
export MCP_B_SCOPE='mcp.tools'
export MCP_B_URL='https://mcp-b.example.com/mcp'

cargo run --release --bin agentgateway -- -f ./gateway.yaml
```

Connect your MCP client to `http://localhost:3000` with `Authorization: Bearer <domain A access token>`
and call a tool on your MCP server.

This profile is configured in standalone YAML. Set `resources` to name the protected resource. They are
sent to AS B when the grant is redeemed. AS A gets only `audience`.

## Optional tool authorization

Add this under the route's `policies` to allow only Alice to call `ping`.

```yaml
mcpAuthorization:
  rules:
  - 'jwt.sub == "alice" && mcp.tool.name == "ping"'
```

The rule controls tool calls. MCP initialization still exchanges the token using the configured scopes.
