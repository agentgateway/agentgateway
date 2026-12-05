## visado integration

This example uses [visado](https://github.com/dyokto/visado) as an `extAuthz` service. visado checks the caller's access token, asks an [AuthZEN](https://openid.net/specs/authorization-api-1_0.html) PDP (OPA here), and on allow replaces the access token with an [OAuth Transaction Token](https://datatracker.ietf.org/doc/draft-ietf-oauth-transaction-tokens/) before the request reaches the backend.

Keycloak issues the access token with `client_credentials`. There are two routes: a plain HTTP backend that echoes the headers it receives, and an MCP server.

### Running the example

Start Keycloak, visado, OPA and the two backends:

```bash
docker compose -f examples/visado/docker-compose.yaml up -d
```

Then run agentgateway:

```bash
cargo run -- -f examples/visado/config.yaml
```

`test.sh` gets a token from Keycloak, prints the Transaction Token the backend received, and checks a few requests:

```bash
./examples/visado/test.sh
```

| Request | Result |
| --- | --- |
| `GET /tickets` with scope `tickets.read` | 200 |
| `POST /tickets` with `tickets.read` only | 403 from the PDP |
| `POST /tickets` with `tickets.write` | 200 |
| `GET /tickets` without a token | 401 |
| MCP `tools/call` to `read_file` | 200 |

visado needs `failureMode: deny` and `packAsBytes: true` on the `extAuthz` policy: it reads MCP arguments from the raw request body.

Note: this is a minimal setup. The Transaction Token signing key in `visado/` is a public demo key, Keycloak runs in dev mode, and visado's gRPC port is published on `127.0.0.1` without TLS. See the [visado documentation](https://github.com/dyokto/visado/blob/main/docs/bindings.md) for real deployments.
