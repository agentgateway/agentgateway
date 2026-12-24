# Observe MCP tool calls by agent with OpenTelemetry and Kyde

One MCP tool call can produce both an inbound server span and an outbound client span. Counting both doubles the apparent activity. This example keeps the server span, associates it with the calling agent and records the MCP result even when HTTP returns 200.

```text
MCP client -> agentgateway -> MCP server
                   |
                   +-> private OTLP/HTTP Collector -> local debug output OR Kyde
```

This is observation only. Neither the Collector nor Kyde can block, stop or approve a call on this path. The MCP request does not go through Kyde.

## Prerequisites

- Standalone agentgateway with a working, authenticated MCP route, a session-aware MCP client and a test server. Use synthetic data and a mock tool with no external effects. Configure strict JWT validation at the gateway with your issuer, audience and trusted signing keys.
- OpenTelemetry Collector **Contrib** with the `otelcol-contrib` binary. The source integration used agentgateway 1.8.1 and Collector Contrib 0.167.0.
- Run the gateway and Collector in the same network namespace for the loopback example. Use a dedicated test gateway. The tracing policy applies across that gateway.
- Use a verified technical JWT subject such as `books-agent`. Reserve these IDs for agents. The gateway must verify the token before emitting `jwt.sub`. The Collector trusts that attribute and does not verify tokens.
- Restrict the OTLP receiver to the gateway. It has no client authentication in this example. The host default is loopback. Keep untrusted processes out of that namespace. If crossing hosts, use an authenticated, encrypted channel with gateway-only access.
- Use one dedicated receiver and authenticated export path per account. Every accepted span uses that path's key. A subject never selects a tenant or grants access.

## 1. Inspect the result locally

Run these commands from this example directory in Bash. The temporary configuration replaces the entire exporter section with a local debug exporter. No account or API key is needed. Use synthetic traffic only because the output goes to the terminal.

```bash
config=collector.yaml
if [[ ! -f "$config" ]]; then config=../../collector/agentgateway.yaml; fi
export KYDE_LISTEN=127.0.0.1:4318
# Keep the disposable test salt in this subshell.
(
export KYDE_SALT="$(openssl rand -hex 32)"
local_config="$(mktemp)"
trap 'rm -f "$local_config"' EXIT
awk '
  /^exporters:/ { print "exporters:\n  debug:\n    verbosity: detailed"; skip=1 }
  /^service:/ { skip=0 }
  !skip { sub(/otlphttp\/kyde/, "debug"); print }
' "$config" > "$local_config"
otelcol-contrib validate --config="file:$local_config" &&
  otelcol-contrib --config="file:$local_config"
)
```

In another terminal, merge the `frontendPolicies.tracing` fragment from `tracing.yaml` into the gateway configuration. In the Score repository, take just that section from `gateway.yaml` and change the Docker host `collector:4318` to `127.0.0.1:4318` for this loopback setup. Preserve the existing routes and authentication, and use only one `frontendPolicies.tracing` section. Restart the test gateway. The Collector receives the raw `to` field, so keep this first hop private and do not mirror the raw spans to other exporters.

Through the gateway, use your MCP client to initialize a session as `books-agent`. Call a mock tool twice with the same input. For example, a test mail tool could accept this MCP request after initialization.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "send_email",
    "arguments": {"to": "one@example.test", "subject": "Synthetic test"}
  }
}
```

Use a new request ID on each call. For a third call change only the recipient to `two@example.test`. After the batch flush, inspect the Collector output.

| Check | Expected result for these three calls |
| --- | --- |
| Count | Three server spans named `tools/call`, no outbound copies |
| Resource | `service.name=books-agent` |
| Session | Same `mcp.session.id` and `gen_ai.tool.name=send_email` on all three |
| Recipient | First two `kyde.entity.recipient` values match, third differs. Neither address nor the subject appears in the projected attributes. |
| Error case | If the mock returns `isError: true` on an additional call, expect an error span even with HTTP 200. |

If there is no output, check the session ID, tool name and authenticated identity. The filter requires a server span for `tools/call`. The Collector drops missing, empty and non-string subjects. It never falls back to `agentgateway.user`, which may identify a person. If another identity source is necessary, map it explicitly to trusted technical IDs before the Collector. The subject must match `^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,99}$`.

## 2. Optionally export to Kyde

End the debug process with Ctrl+C. Continue in the same shell. Load a project key as `KYDE_KEY` and a stable, private 32-byte random value encoded as hex as `KYDE_SALT` from your secret manager. Reuse the same project salt across restarts. Different salts produce different fingerprints. Use a separate authenticated export path per account.

```bash
export KYDE_INGEST=https://score.kyde.com
: "${KYDE_KEY:?Load the project key first}"
: "${KYDE_SALT:?Load the project salt first}"
otelcol-contrib validate --config="file:$config" &&
  otelcol-contrib --config="file:$config"
```

The Collector sends OTLP/HTTP JSON with the `x-kyde-key` header. The exporter appends `/v1/traces` to the base URL. Repeat the synthetic calls and check the agent and session in Kyde. A new workspace needs a learned baseline before a drift demonstration. Three calls alone do not establish one.

## Data boundary

Use only technical, opaque IDs for the agent, tool and session. The subject pattern checks syntax only. A personal name could match it. Tool names and session IDs pass through as strings. Before connecting custom or unfamiliar instrumentation, inspect its complete output locally with the debug exporter above and synthetic traffic. Check IDs and other metadata for sensitive values. Keep raw traces, debug output and secrets private.

The Collector discards outbound child spans, events, links (including their attributes), trace state and status messages. It clears attributes and schema URLs on both the resource and the instrumentation scope. It also clears the scope name and version before grouping by agent. The resource carries `service.name`. Span attributes retain `gen_ai.tool.name`, `mcp.session.id` and an optional `kyde.entity.recipient`. Trace and span IDs, timing, flags and status can still travel with the span.

For one nonempty string, the fingerprint is SHA-256 over the UTF-8 bytes of `salt|to` with no normalization. Case and whitespace matter. Missing salt or a non-string recipient yields no fingerprint. Keep a persistent, private random salt per account. Repeated values are linkable within that salt. This example does not compute an argument digest or capture a model name.

## Reading the counts

Dropping outbound copies prevents counting both sides of the same call. Delivery retries can still count the same server span again. A failed send is an attempt. A fingerprint identifies its reported target and does not prove delivery. An MCP error can occur even with HTTP 200.
