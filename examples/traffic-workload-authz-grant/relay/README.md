# WAG, relay mode

The agent already holds a Workload Authorization Grant (WAG). It got the WAG from its
platform's Workload Identity Provider (WIP), issued for the API's authorization server. The agent
sends the WAG to agentgateway. The gateway presents it to the authorization server, gets an
access token, and calls the API with that token. The access token never reaches the agent.

This needs **no WAG-specific policy**. `backendAuth.oauthTokenExchange` with the RFC 7523
jwt-bearer grant does it today. The [`local/`](../local/) demo shows the other mode, where the
agent sends its own workload credential and the gateway gets the WAG. That mode needs the
`workloadAuthorizationGrant` policy.

This demo reuses the WIP, authorization server and API from [`local/`](../local/), which are
built on [`@agentregistrar/wag`](https://github.com/agentregistrar/wag).

| Process | Port | Plays |
|---|---|---|
| [`../local/wip.ts`](../local/wip.ts) | 8701 | the platform's **Workload Identity Provider**. Here the agent calls it directly to get its WAG |
| [`../local/authorization-server.ts`](../local/authorization-server.ts) | 8702 | the API's **authorization server**: verifies the WAG and issues an access token |
| [`../local/api.ts`](../local/api.ts) | 8703 | the **protected API** |
| agentgateway | 3041 | presents the agent's WAG and attaches the access token |

```
agent ──RFC 8693 (credential in, WAG for aud=AS out)──▶ wip.ts
  │
  └──Bearer <WAG>──▶ agentgateway ──RFC 7523 jwt-bearer (assertion=WAG, resource), no client auth──▶ authorization-server.ts
                          └──Authorization: Bearer <access token>──▶ api.ts
```

## Prerequisites

- Rust toolchain (the gateway runs with `cargo run`)
- [Bun](https://bun.sh)
- `curl`, `jq`

## Run it

Start the services, from the repository root:

```bash
examples/traffic-workload-authz-grant/local/start.ts
```

In a second terminal, start the gateway:

```bash
cargo run -- -f examples/traffic-workload-authz-grant/relay/config.yaml
```

This gateway listens on 3041 and uses its own admin ports, so it can run next to the `local/`
demo's gateway. On first start the gateway writes a generated `config.session.key` into
`config.yaml`; don't commit it.

## 1. The agent gets a WAG and calls the API

```bash
# The agent's own credential, from the kubelet / SPIRE stand-in.
CRED=$(curl -s localhost:8701/workload-credential -d workload=relay-agent)

# The agent asks the WIP for a WAG for the API's authorization server.
WAG=$(curl -s localhost:8701/token \
  -d grant_type=urn:ietf:params:oauth:grant-type:token-exchange \
  --data-urlencode "subject_token=$CRED" \
  -d subject_token_type=urn:ietf:params:oauth:token-type:jwt \
  -d requested_token_type=urn:ietf:params:oauth:token-type:wag \
  -d audience=http://localhost:8702 -d scope=tickets:read | jq -r .access_token)
echo "$WAG" | jq -R 'split(".")[1] | @base64d | fromjson'

curl -s localhost:3041/tickets -H "Authorization: Bearer $WAG" | jq .token
```

The WAG's `aud` is the authorization server, `http://localhost:8702`, not the gateway. WAG
section 5.1 requires that: a WAG is always addressed to one authorization server. The gateway
sent the authorization server:

```
grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer
assertion=<WAG>
resource=http://localhost:8703
scope=tickets:read
```

There is no client authentication, which is optional in WAG (section 5). The API receives an
access token for `http://localhost:8703`, and the WAG is not forwarded.

## 2. Caching rarely helps

The gateway caches the access token, keyed on the WAG. The same WAG again is served from the
cache. A new WAG is a new cache key, so it is exchanged again:

```bash
curl -s -o /dev/null localhost:3041/tickets -H "Authorization: Bearer $WAG"   # cached
curl -s localhost:8702/agents | jq                                           # exchanges: 1
```

Agents are expected to get a new WAG often: it lives 60 seconds in this demo, and each `jti` can
be used once. An agent that gets a new WAG per request causes an authorization-server exchange
per request.

## 3. What gets rejected

The gateway forwards whatever token it is given. The authorization server verifies it, and the
gateway answers `400`, because in this mode the WAG is the caller's credential.

| Input | Who rejects it | Reason in the authorization server log |
|---|---|---|
| no token | gateway, before any exchange | |
| a WAG with a changed `sub` | authorization server | `invalid_grant`: signature verification failed |
| a WAG issued for another authorization server (`audience=http://localhost:8799`) | authorization server | `invalid_target`: WAG audience is not permitted |
| the workload credential instead of a WAG | authorization server | `invalid_grant`: issuer is not in trusted registrations |
| a WAG the authorization server has already accepted | authorization server | `invalid_grant`: `jti` has already been consumed |
| a route whose `resource` the authorization server does not serve (`/wrong-resource`) | authorization server | `invalid_target`: resource is not permitted |

The `local/` demo answers `502` when the authorization server rejects a request, since there
the caller's credential was already accepted by the WIP. Here the WAG is what the caller sent,
so a rejection is the caller's problem. The gateway logs the reason at debug level in
`agentgateway::http::auth::oauth`.

## Run all of it

```bash
examples/traffic-workload-authz-grant/relay/try-it.sh
```

## Why the gateway does not verify the WAG

It would be easy to put `jwtAuth` in front of this route with the WIP's keys. Don't.

- **The WAG is not addressed to the gateway.** Its `aud` is the authorization server. A JWT
  recipient must reject a token whose `aud` does not identify it (RFC 7519 section 4.1.3;
  RFC 8725 section 3.9). The gateway is not a recipient here. It carries the WAG to the
  recipient for the agent.
- **The authorization server already checks everything.** It checks the signature against the
  WIP's keys, `typ`, `aud`, expiry, single use of `jti`, the subject and `resource`. Every
  rejection in the table above is a token the gateway forwarded unchanged.
- **The gateway can't be used to send a WAG elsewhere.** The authorization server's address is
  fixed in config. A WAG for another authorization server fails the `aud` check there.
- **Unverified tokens can't poison the cache.** It is keyed on the exact WAG, so a forged
  token never matches an entry cached for a real one.

### What goes wrong if you verify it anyway

- **Audience confusion.** For `jwtAuth` to accept the WAG, the gateway must accept tokens whose
  `aud` is the authorization server. Every WAG for that authorization server then authenticates
  to the gateway, including WAGs issued for the agent to use directly. The gateway has become a
  second relying party that the WIP never issued the grant to.
- **Trust configured twice.** The WIP's issuer and keys must be set up at the authorization
  server and at the gateway, and kept in step through key rotation.
- **It adds nothing the authorization server doesn't do.** The authorization server still
  verifies every WAG. A gateway check only filters out junk early, and it can't enforce
  single use of `jti` without sharing state with the authorization server.
- **Reading claims without verifying is worse.** A policy on the WAG's `sub`, read without
  checking the signature, lets the caller pick any identity.

If you need per-agent policy at the gateway, have the agent authenticate to the gateway with its
own credential. That is the [`local/`](../local/) demo's mode: the gateway verifies the
credential, and the WIP and authorization server do the rest.

There is one case where the gateway *would* have to verify the WAG: a cache keyed on the WAG's
claims (WIP, `sub`, `resource`, scope) instead of the WAG itself, so that an agent sending a new
WAG per request still hits the cache. Without verification, a forged WAG naming a known `sub`
would get that agent's cached access token. agentgateway doesn't do this.

## Other limits of relay mode

- **The agent must know the authorization server.** It asks the WIP for a WAG for that
  authorization server, usually found from the API's protected resource metadata. In the
  `local/` mode, the gateway config holds that.
- **Reusing a WAG is fragile.** A reused WAG works only while the same gateway instance still has
  it cached. After an eviction or a restart, or when a load balancer sends the request to another
  gateway replica, the gateway presents the WAG again and the authorization server rejects it as
  a replay. Agents should treat each WAG as single-use: get a new one per request, or at least
  after a `400`.
- **The agent sees only `400`.** The authorization server's `error` and `error_description`
  are logged, not returned, so the agent can't tell an expired or replayed WAG from a
  misconfigured route.

What relay mode gives you: the agent holds only a short-lived WAG bound to one authorization
server. The access token and the API call stay at the gateway.

## Relay or exchange

| | relay (this demo) | exchange ([`local/`](../local/)) |
|---|---|---|
| The agent sends | a WAG | its own workload credential |
| Who gets the WAG | the agent | the gateway |
| Gateway policy | `oauthTokenExchange`, `grantType: jwtBearer` (works today) | `workloadAuthorizationGrant` |
| The agent must know the authorization server | yes | no |
| Cache key | the WAG (changes per request) | the workload credential (stable) |
| Authorization server rejects | `400` | `502` |
| Per-agent policy at the gateway | no; don't verify the WAG | yes, on the workload credential |

## The gateway config

[`config.yaml`](config.yaml):

```yaml
backendAuth:
  oauthTokenExchange:
    host: http://localhost:8702/token
    grantType: jwtBearer               # the WAG from the Authorization header is the assertion
    resources: [http://localhost:8703] # RFC 8707 resource: the API the access token is for
    scopes: [tickets:read]             # within the WAG's scope claim
    # no clientAuth: optional in WAG section 5
```
