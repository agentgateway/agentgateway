# Workload Authorization Grant (WAG)

These examples show how agentgateway uses the **Workload Authorization Grant**
([draft-carleton-workload-authz-grant](https://datatracker.ietf.org/doc/draft-carleton-workload-authz-grant/))
so an agent or other workload can call a third-party API **as itself**, with no shared API key
and no per-agent OAuth client at that API.

> The draft is an early, exploratory individual draft, and it may change. These examples
> follow `-02`.

## What is WAG?

WAG is the workload version of [Cross App Access (ID-JAG)](../traffic-cross-app-access/).
ID-JAG moves a *user's* identity across a trust boundary. WAG moves a *workload's* identity:
the agent acts on its own behalf, and no user is involved.

- The **Platform** that runs the agents has a **Workload Identity Provider (WIP)**. The WIP
  signs a short-lived JWT for one agent: the WAG (`typ: oauth-wag+jwt`, `sub` = the agent's
  identifier, `aud` = the resource authorization server).
- The agent presents the WAG at the resource **authorization server (AS)** with the RFC 7523
  JWT bearer grant and the RFC 8707 `resource` parameter. The AS identifies the agent from the
  grant: it "MUST NOT require a client registration per Agent", and the agent "MAY make the
  token request without client authentication" (draft section 5).
- The AS administrator registers the WIP **once** (its issuer and keys). After that the AS
  accepts any agent from that WIP, including agents it has never seen, and identifies each one
  by (`iss`, `sub`). It returns an access token audience-restricted to the resource. No refresh
  token is issued; the agent gets a new WAG to renew.

```
                     (once)  AS admin registers the WIP issuer
agent ──workload credential──▶ agentgateway ──RFC 8693: credential in, WAG out──▶ platform WIP
                                    ├──jwt-bearer: assertion=WAG, resource=API──▶ resource AS
                                    │                         ◀──access token──┘
                                    └──Authorization: Bearer <access token>──▶ API
```

| | ID-JAG (Cross App Access) | WAG |
|---|---|---|
| Acts for | a user | the workload itself |
| Grant signed by | the user's enterprise IdP | the platform's Workload Identity Provider |
| Grant `typ` | `oauth-id-jag+jwt` | `oauth-wag+jwt` |
| Client auth at the resource AS | SHOULD be required, unless the ID-JAG is sender-constrained (ID-JAG section 4.4) | optional; the AS must not require a registration per agent (WAG section 5) |
| AS trust setup | client registration plus IdP trust | one WIP registration; no per-agent setup |
| AS metadata | | `authorization_grant_profiles_supported` contains `urn:ietf:params:oauth:grant-profile:wag` |

The grant itself comes from the platform. How a workload gets one is outside the draft; the
draft registers the token type `urn:ietf:params:oauth:token-type:wag` for platforms that issue
WAGs by RFC 8693 token exchange. agentgateway never signs a WAG. It either exchanges the
workload's own credential for one at the platform's WIP and presents it, so the workload needs
no WAG support of its own, or presents a WAG the workload already holds ([`relay/`](relay/)). (Hosted agent platforms such as Claude Managed Agents present their WAGs to the
authorization server themselves; there is no gateway step to configure.)

## The demos

| Demo | What it shows | External accounts |
|---|---|---|
| **[`local/`](local/)** | **Start here.** The full exchange against an authorization server and API built on [`@agentregistrar/wag`](https://github.com/agentregistrar/wag), an independent open-source WAG implementation, with a local Workload Identity Provider: the success path, caching, and the rejections. | none |
| **[`relay/`](relay/)** | The agent already holds a WAG and the gateway presents it, with plain `oauthTokenExchange`. Covers why the gateway does not verify the WAG, and the limits of this mode. Uses the `local/` services. | none |

## How the gateway is configured

### The workload sends its own credential

The workload sends its own credential (for example a Kubernetes service account token or a
SPIFFE JWT-SVID). The `backendAuth.workloadAuthorizationGrant` policy exchanges it for a WAG at
the platform's WIP (RFC 8693, `requested_token_type=urn:ietf:params:oauth:token-type:wag`),
then presents the WAG to the authorization server (RFC 7523). This is the pattern the MCP
authorization extension for workload identity federation describes.

```yaml
backendAuth:
  workloadAuthorizationGrant:
    workloadIdentityProvider:
      host: https://wip.platform.example/token
      # clientAuth:  optional, if the WIP authenticates the gateway
    authorizationServer:
      host: https://as.saas.example/token
      # clientAuth:  optional, if the AS authenticates the gateway
    audience: https://as.saas.example   # the AS issuer; the WIP binds the WAG to it (aud)
    resources:
    - https://api.saas.example          # RFC 8707 resource, sent to the AS; the access token's audience
    scopes: [tickets:read]              # optional; asserted in the WAG's scope claim
    # accessTokenScopes: optional; scopes for the access token request, which sends none by default
    # subjectToken:      defaults to a JWT read from the Authorization Bearer header
```

The shape matches `crossAppAccess`. As in ID-JAG, the WAG's `scope` claim lists the scopes the
WIP asserts, and the authorization server grants all or a subset of them (WAG section 5.1). So
the access token request sends no `scope` unless `accessTokenScopes` is set (`scope` is optional
there, RFC 7521 section 4.1). This differs from `crossAppAccess`, whose access token request
sends `scopes` by default. If `accessTokenScopes` asks for scopes outside `scopes`, the gateway
warns at load time.

- **Client authentication at the authorization server is optional and off by default.** WAG
  authorization servers identify the workload from the grant, so usually there is nothing to
  configure. Set `authorizationServer.clientAuth` if the AS also authenticates the gateway as a
  client; the draft lists "the Platform authenticating as a client" as a possible hardening
  (section 9). Credentials configured for one endpoint are never sent to the other.
- **`resource` is sent to the authorization server.** In Cross App Access it is sent to the IdP
  instead.
- **The access token is cached**, keyed on the workload credential, and never outlives it. It
  replaces the workload's credential on the upstream request. Each WAG is presented once.
- **Rejections are not passed through.** A rejection from the WIP becomes `400` (the caller's
  credential is bad); a rejection from the authorization server becomes `502` (the credential
  was accepted, so the problem is on the gateway's side). The reason is logged at debug level
  in `agentgateway::http::auth::oauth`.

On Kubernetes, the same policy is an `AgentgatewayPolicy` (or a policy on an
`AgentgatewayBackend`). Endpoints take a `url` or a `backendRef`, and `clientAuth` reads its
secret from a Kubernetes `Secret`:

```yaml
apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: tickets-wag
spec:
  targetRefs:
  - group: gateway.networking.k8s.io
    kind: HTTPRoute
    name: tickets
  backend:
    auth:
      workloadAuthorizationGrant:
        workloadIdentityProvider:
          url: https://wip.platform.example/token
        authorizationServer:
          url: https://as.saas.example/token
        audience: https://as.saas.example
        resources:
        - https://api.saas.example
        scopes:
        - tickets:read
```

### The workload sends a WAG

If the workload already has a WAG for the authorization server, the gateway only has to present
it. The existing `oauthTokenExchange` policy does that with the jwt-bearer grant:

```yaml
backendAuth:
  oauthTokenExchange:
    host: https://as.saas.example/token
    grantType: jwtBearer                # the WAG from the Authorization header is the assertion
    resources: [https://api.saas.example]
    scopes: [tickets:read]
```

The WAG is addressed to the authorization server, not the gateway, so the gateway passes it on
without verifying it; the authorization server verifies it. A rejection becomes `400`, because
the WAG is the caller's credential. See [`relay/`](relay/) for the reasoning and the limits of
this mode.
