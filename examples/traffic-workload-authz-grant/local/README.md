# WAG, fully local

A workload (an agent) calls an API through agentgateway with nothing but its own workload
credential. The gateway trades that credential for a Workload Authorization Grant (WAG) at the
platform's Workload Identity Provider (WIP), exchanges the WAG at the API's authorization server
for an access token, and calls the API with that token. Everything runs on your machine, and no
accounts are needed.

The authorization server and the API use [`@agentregistrar/wag`](https://github.com/agentregistrar/wag),
an independent open-source WAG implementation, so the gateway's requests are checked by code
written against the draft, not by code written for this demo.

| Process | Port | Plays |
|---|---|---|
| [`wip.ts`](wip.ts) | 8701 | the agent platform's **Workload Identity Provider**: exchanges workload credentials for WAGs (RFC 8693) and publishes its keys. It also stands in for the kubelet / SPIRE agent that issues workload credentials |
| [`authorization-server.ts`](authorization-server.ts) | 8702 | the API's **authorization server**: the library's WAG token endpoint, with one registration for the platform |
| [`api.ts`](api.ts) | 8703 | the **protected API**: verifies the access token with the library and echoes it |
| agentgateway | 3040 | gets the WAG, exchanges it, and attaches the access token |

```
workload ──Bearer <workload credential>──▶ agentgateway ──RFC 8693 (requested_token_type=wag, audience=AS)──▶ wip.ts
                                                │                        ◀──WAG──┘
                                                ├──RFC 7523 jwt-bearer (assertion=WAG, resource), no client auth──▶ authorization-server.ts
                                                └──Authorization: Bearer <access token>──▶ api.ts
```

The authorization server verifies the WAG with the WIP's published keys. It has one
registration, for the platform, and nothing configured per workload.

## Prerequisites

- Rust toolchain (the gateway runs with `cargo run`)
- [Bun](https://bun.sh) (runs the TypeScript files directly). Without it installed, run a file
  with `npx --yes bun@1 run --install=force <file>`; `--install=force` is what lets Bun fetch
  the library
- `curl`, `jq`

## Run it

Start the three services in one process:

```bash
examples/traffic-workload-authz-grant/local/start.ts
```

Bun installs the library automatically on first run; each file pins it in its import
(`@agentregistrar/wag@0.2.0`, which has no dependencies of its own). `--install=force` enables
this even with an existing `node_modules` directory. To run the services separately, start
`wip.ts`, `authorization-server.ts` and `api.ts` the same way.

In a second terminal, from the repository root, start the gateway:

```bash
cargo run -- -f examples/traffic-workload-authz-grant/local/config.yaml
```

> On first start the gateway writes a generated `config.session.key` into `config.yaml`. That
> is normal agentgateway behavior; don't commit it.

## 1. The workload calls the API

```bash
# The kubelet / SPIRE stand-in issues the workload a credential, audience-bound to the WIP.
CRED=$(curl -s localhost:8701/workload-credential -d workload=report-builder)
echo "$CRED" | jq -R 'split(".")[1] | @base64d | fromjson'

curl -s localhost:3040/tickets -H "Authorization: Bearer $CRED" | jq .token
```

The API receives an access token issued by the authorization server, with audience
`http://localhost:8703` and scope `tickets:read`. Its `sub` is the authorization server's key
for the workload: the platform registration plus the WAG's `sub`
(`spiffe://acme.example/ns/agents/sa/report-builder`), since WAG section 4 identifies an agent
by (issuer, `sub`). The workload credential is not forwarded.

On the first step the gateway sent the WIP:

```
grant_type=urn:ietf:params:oauth:grant-type:token-exchange
subject_token=<credential>
subject_token_type=urn:ietf:params:oauth:token-type:jwt
requested_token_type=urn:ietf:params:oauth:token-type:wag
audience=http://localhost:8702
scope=tickets:read
```

The WIP verified the credential and signed a WAG for that workload (`typ: oauth-wag+jwt`,
`aud` the authorization server, 60-second lifetime, unique `jti`). It returned the WAG with
`issued_token_type=urn:ietf:params:oauth:token-type:wag` and `token_type=N_A`; the gateway
refuses any other combination.

On the second step the gateway sent the authorization server:

```
grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer
assertion=<WAG>
resource=http://localhost:8703
```

There is no `scope` parameter. The WAG's `scope` claim already says `tickets:read`, and the
authorization server grants from it (WAG section 5.1). Set `accessTokenScopes` to send one.

There is no `client_id` and no client secret: this configuration sets no `clientAuth`, which is
optional in WAG. Unlike Cross App Access, `resource` goes on this second request, not the first.

## 2. Caching

Send the same request again with the same credential. Neither the WIP nor the authorization
server sees a new request: the gateway caches the access token, keyed on the workload
credential. Each WAG is still presented only once.

```bash
curl -s localhost:3040/tickets -H "Authorization: Bearer $CRED" > /dev/null
curl -s localhost:8702/agents | jq
```

## 3. A new workload needs no setup

```bash
curl -s -o /dev/null -w '%{http_code}\n' localhost:3040/tickets \
  -H "Authorization: Bearer $(curl -s localhost:8701/workload-credential -d workload=ticket-triager)"
curl -s localhost:8702/agents | jq
```

The platform created `ticket-triager`; the authorization server accepts it on first sight.

## What gets rejected

| Input | Who rejects it | Gateway answers |
|---|---|---|
| no credential | gateway, before any exchange | `400` |
| expired credential (`-d ttl=-60`) | gateway, before any exchange | `401` |
| credential the platform did not sign (`-d forge=1`) | WIP (`invalid_grant`) | `400` |
| access token for an API the authorization server does not serve (route `/wrong-resource`) | authorization server (`invalid_target`) | `502` |

A rejection by the WIP means the caller's credential is bad, so the gateway answers `400`. A
rejection by the authorization server comes after the credential was accepted, so the problem
is on the gateway's side and it answers `502`, the same as for Cross App Access. To see the
`error` and `error_description` in the gateway log, start it with:

```bash
RUST_LOG=info,agentgateway::http::auth::oauth=debug cargo run -- -f examples/traffic-workload-authz-grant/local/config.yaml
```

The authorization server also rejects WAGs presented to it directly: a second presentation of
the same WAG (`invalid_grant`, the `jti` was already used), no `resource` (`invalid_target`),
and a `scope` beyond the grant's `scope` claim (`invalid_scope`). Its log prints each reason.

## Run all of it

[`try-it.sh`](try-it.sh) runs every scenario above and checks each result:

```bash
examples/traffic-workload-authz-grant/local/try-it.sh
```

## The gateway config

[`config.yaml`](config.yaml):

```yaml
backendAuth:
  workloadAuthorizationGrant:
    workloadIdentityProvider:
      host: http://localhost:8701/token # clientAuth is optional, if your WIP requires it
    authorizationServer:
      host: http://localhost:8702/token # clientAuth is optional; unset, none is sent
    audience: http://localhost:8702     # the AS issuer; becomes the WAG's aud
    resources:
    - http://localhost:8703             # RFC 8707 resource, sent to the AS; the access token's audience
    scopes: [tickets:read]              # asserted in the WAG's scope claim; the access token
                                        # request sends no scope unless accessTokenScopes is set
    # subjectToken defaults to a JWT from the Authorization Bearer header
```

The shape matches `crossAppAccess`: the two endpoints, then `audience`, `resources`, `scopes`,
`accessTokenScopes` and `subjectToken`. The differences are the token type the first step
requests, `resource` going to the authorization server instead of the first step, and
`clientAuth` being optional on both endpoints.

## The services

- **`authorization-server.ts`** configures the library's `createWagTokenEndpoint` with one
  provider registration (the WIP's issuer, restricted to `spiffe://acme.example/` subjects), the
  one API it serves, and the scopes it may issue. The library discovers the WIP's keys from its
  RFC 8414 metadata and checks `typ`, signature, `aud`, expiry, single-use `jti`, the subject
  prefix and `resource`, then issues an RFC 9068 `at+jwt`. The file adds one policy of its own:
  it grants only from the scopes the WAG asserts (WAG section 5.1). It also lists the workloads it has
  seen at `GET /agents`.
- **`wip.ts`** is the platform's side. The draft leaves how a workload gets its grant to the
  platform; this one uses RFC 8693 token exchange, verifies the workload credential, and signs
  the WAG with the library's `signWagToken`.
- **`api.ts`** verifies access tokens with the library's `createAccessTokenVerifier`.

They are teaching aids: in-memory state, plain HTTP on localhost, keys generated at startup.
Don't deploy them.
