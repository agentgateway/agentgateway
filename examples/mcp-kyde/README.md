# Observe MCP tool calls by agent with OpenTelemetry and Kyde

One MCP tool call can produce both an inbound server span and an outbound client span. Counting both doubles the apparent activity. This example keeps the server span, associates it with the calling agent and records the MCP result even when HTTP returns 200.

```text
MCP client -> agentgateway -> MCP server
                   |
                   +-> private OTLP/HTTP Collector -> local debug output OR Kyde
```

This is observation only. Neither the Collector nor Kyde can block, stop or approve a call on this path. The MCP request does not go through Kyde.

## Prerequisites

- Standalone agentgateway with a working, authenticated MCP route, a session-aware MCP client and a test server. Use synthetic data and a mock tool with no external effects. For a route example see [MCP authentication](../mcp-authentication/).
- OpenTelemetry Collector **Contrib** with the `otelcol-contrib` binary. The source integration used agentgateway 1.8.1 and Collector Contrib 0.167.0.
- Run the gateway and Collector in the same network namespace for the loopback example. Use a dedicated test gateway. The tracing policy applies across that gateway.
- Use an opaque service identifier such as `books-agent` as the authenticated JWT subject. Tool names and session IDs must also be suitable for export.

## 1. Inspect the result locally

Run these commands from this example directory in Bash. The temporary configuration replaces the entire exporter section with a local debug exporter. No account or API key is needed. Use synthetic traffic only because the output goes to the terminal.

```bash
export KYDE_LISTEN=127.0.0.1:4318
export KYDE_SALT="$(openssl rand -hex 32)"
local_config="$(mktemp)"
trap 'rm -f "$local_config"' EXIT
awk '
  /^exporters:/ { print "exporters:\n  debug:\n    verbosity: detailed"; skip=1 }
  /^service:/ { skip=0 }
  !skip { sub(/otlphttp\/kyde/, "debug"); print }
' collector.yaml > "$local_config"
otelcol-contrib validate --config="file:$local_config" &&
  otelcol-contrib --config="file:$local_config"
```

In another terminal, merge [tracing.yaml](tracing.yaml) into the gateway configuration. It is a fragment. Preserve the existing routes and authentication, and use only one `frontendPolicies.tracing` section. Restart the test gateway. The Collector receives the raw `to` field, so keep this first hop private and do not mirror the raw spans to other exporters.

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

If there is no output, check the session ID, tool name and authenticated identity. The filter requires a server span for `tools/call`. A nonempty `jwt.sub` takes precedence over `agentgateway.user`. The chosen ID must match `^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,99}$`.

## 2. Optionally export to Kyde

End the debug process with Ctrl+C. Load a project key as `KYDE_KEY` and a stable, private 32-byte random value encoded as hex as `KYDE_SALT` from your secret manager. Replace the disposable smoke-test salt. Reuse the same project salt across restarts. Different salts produce different fingerprints. Use a separate authenticated export path per account.

```bash
export KYDE_INGEST=https://score.kyde.com
: "${KYDE_KEY:?Load the project key first}"
: "${KYDE_SALT:?Load the project salt first}"
otelcol-contrib validate --config=file:collector.yaml &&
  otelcol-contrib --config=file:collector.yaml
```

[collector.yaml](collector.yaml) sends OTLP/HTTP JSON with the `x-kyde-key` header. The exporter appends `/v1/traces` to the base URL. Repeat the synthetic calls and check the agent and session in Kyde. A new workspace needs a learned baseline before a drift demonstration. Three calls alone do not establish one.

## Data boundary

The Collector clears resource and scope attributes and drops span events. It groups by agent using `groupbyattrs`. Span attributes retain the tool, session and optional recipient fingerprint. Standard trace metadata such as IDs, timing and status still travels with the span. Inspect actual output before using any other instrumentation.

The fingerprint is SHA-256 over the UTF-8 bytes of `salt|to` for one nonempty string, without normalization. Missing salt or a non-string recipient yields no fingerprint. Repeated values remain linkable. This example does not compute an argument digest or capture a model name, so it cannot infer repeated identical arguments or model changes.
