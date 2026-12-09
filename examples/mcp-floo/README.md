## Floo Example

This example shows how to use agentgateway to proxy requests to [Floo](https://getfloo.com), a remote MCP server for building and running production web apps with your agent: hosting, Postgres, auth, scheduled jobs and storage, managed through MCP. Floo exposes 40 tools over Streamable HTTP at `https://api.getfloo.com/mcp`.

### Running the example

Set your Floo API key. You can create one in your Floo account; the gateway itself does not store it in this example, clients present it on each request (see below).

```bash
export FLOO_KEY=<your-floo-api-key>
cargo run -- -f examples/mcp-floo/config.yaml
```

Let's look at the config to understand what's going on.

```yaml
mcp:
  port: 3000
  policies:
    backendAuth:
      passthrough: {}
  targets:
  - name: floo
    mcp:
      host: https://api.getfloo.com/mcp
```

We have a few concepts to understand here:
* `mcp.port` is the port the MCP server listens on.
* `mcp.targets` contains the MCP servers exposed through the gateway.
* `mcp` targets connect to a remote MCP server over HTTP. Here the target is Floo's remote server, which uses the Streamable HTTP transport.
* `backendAuth.passthrough` forwards the client's validated `Authorization` header to Floo, so each client brings its own credential and the gateway never holds a shared Floo key.

Floo accepts either OAuth or an API key sent as `Authorization: Bearer $FLOO_KEY`. With the passthrough policy above, send that header to the gateway and it reaches Floo unchanged. To protect the gateway endpoint itself with JWT authentication or MCP authorization rules on top of this, see the [authorization](../mcp-authorization) and [authentication](../mcp-authentication) examples.

Now that we have the gateway running, we can use the [mcpinspector](https://github.com/modelcontextprotocol/inspector) to try it out.
```bash
npx @modelcontextprotocol/inspector
```
Once the inspector is running, it will present the port that it's running on, and then you can navigate to it in your browser.

Set the transport to Streamable HTTP, the URL to `http://localhost:3000/mcp`, and the `Authorization` header to `Bearer $FLOO_KEY`.

Agentgateway supports both SSE (served under `/sse`) and streamable HTTP (served under `/mcp`).

Once you're connected, you can navigate to the tools tab and see the Floo tools available through the gateway, for creating and deploying apps, managing Postgres, auth, scheduled jobs, and storage.

For more on Floo's MCP server, see the [Floo MCP guide](https://getfloo.com/docs/guides/mcp).

Floo offers a 7-day free trial.
