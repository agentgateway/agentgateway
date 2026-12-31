## Examples

This directory contains examples of how to use agentgateway. Gateway examples
are named `<type>-<name>`, where `type` is one of `mcp`, `llm`, or `traffic`.

Integration examples may instead use the upstream project's name when they
span more than one agentgateway traffic type.

### Integrations

* [netbird-agent-network](netbird-agent-network/README.md): authenticate and
  authorize OpenAI and Anthropic traffic with NetBird Agent Network before
  routing it through a private agentgateway listener. Includes Kubernetes and
  standalone Docker Compose deployments.
* [openshell](openshell/README.md): run OpenShell sandbox workloads behind a
  dedicated agentgateway-managed Kubernetes Gateway.
* [render-deploy](render-deploy/README.md): deploy standalone agentgateway on
  Render with a public HTTPS URL, a persistent `/config` disk, and a Blueprint
  (`render.yaml`).

### MCP

* [mcp-basic](mcp-basic/README.md): the simplest way to get started with agentgateway, exposing a single MCP server over Stdio.
* [mcp-multiplex](mcp-multiplex/README.md): multiplex multiple MCP targets on a single listener.
* [mcp-keyed-rate-limit](mcp-keyed-rate-limit/README.md): allow each client its own allowance for each tool on each server.
* [mcp-guardrails/expression](mcp-guardrails/expression/README.md): deny MCP calls and mask request/response text with CEL guardrails.
* [mcp-authorization](mcp-authorization/README.md): apply JWT authentication and MCP authorization policies to incoming requests.
* [mcp-authzen](mcp-authzen/README.md): authorize MCP tool calls based OpenID [AuthZEN](https://openid.net/specs/openid-authzen-authorization-api-1_0-ID1.html) standard.
* [mcp-authentication](mcp-authentication/README.md): authenticate MCP clients and protect MCP traffic.
* [mcp-tls](mcp-tls/README.md): terminate TLS connections.
* [mcp-openapi](mcp-openapi/README.md): serve an OpenAPI specification as MCP tools.
* [mcp-apps](mcp-apps/README.md): proxy MCP Apps (interactive tool UIs) across multiplexed targets.
* [mcp-telemetry](mcp-telemetry/README.md): visualize traces and metrics for MCP calls.

### LLM

* [llm-basic](llm-basic/README.md): proxy LLM requests to OpenAI and Anthropic with provider-specific model prefixes.
* [llm-context-compression](llm-context-compression/README.md): shrink LLM request context with Headroom through external authorization.
* [llm-cost-routing](llm-cost-routing/README.md): classify LLM requests with CEL and route the same public model name to different upstream models.
* [llm-ollama-postgres](llm-ollama-postgres/README.md): proxy local Ollama models and store request logs in Postgres.
* [llm-keyed-rate-limit](llm-keyed-rate-limit/README.md): give every caller its own local rate limit buckets, keyed by JWT claims and the requested model.
* [llm-prompt-enrichment](llm-prompt-enrichment/README.md): append or prepend prompts to agentgateway AI requests.
* [llm-prompt-guard](llm-prompt-guard/README.md): configure prompt guards for LLM requests and responses.
* [llm-semantic-routing](llm-semantic-routing/README.md): use vLLM Semantic Router for cost-based or tier-aware semantic model selection.
* [llm-standalone-epp](llm-standalone-epp/README.md): run agentgateway as the sidecar proxy next to a standalone EPP deployment on Kubernetes.
* [llm-telemetry](llm-telemetry/README.md): export traces for LLM backend calls.

### Traffic

* [traffic-http](traffic-http/README.md): use agentgateway as a standard HTTP proxy.
* [traffic-egress-proxy](traffic-egress-proxy/README.md): use agentgateway as an allowlisted CONNECT egress proxy with dynamic public backends and a fixed in-cluster route.
* [traffic-a2a](traffic-a2a/README.md): proxy [A2A](https://a2aproject.github.io/A2A/) traffic.
* [traffic-aws-agentcore](traffic-aws-agentcore/README.md): proxy AWS AgentCore traffic with JWT auth and user-id header forwarding.
* [traffic-aws-web-identity](traffic-aws-web-identity/README.md): sign AWS requests as each caller, exchanging the caller's OIDC token for their own AWS session with `AssumeRoleWithWebIdentity`.
* [traffic-cognito](traffic-cognito/README.md): authenticate requests with Amazon Cognito access tokens and restrict a path to a Cognito group.
* [traffic-token-exchange](traffic-token-exchange/README.md): exchange inbound user credentials for per-upstream tokens — via `extAuthz` + CEL, the `backendAuth.oauth` RFC 8693 token-exchange grant, or the RFC 7523 JWT bearer grant.
* [traffic-cross-app-access](traffic-cross-app-access/README.md): use Cross App Access (OAuth Identity Assertion Authorization Grant / ID-JAG) to exchange an authenticated user's identity for a backend-scoped access token — with local Keycloak, xaa.dev, or Okta+Auth0 demos.
* [traffic-workload-authz-grant](traffic-workload-authz-grant/README.md): use the Workload Authorization Grant (WAG) so an agent calls an API as itself, with no per-agent client registration. The `backendAuth.workloadAuthorizationGrant` policy exchanges the agent's workload credential for a WAG at the platform's Workload Identity Provider and presents it to the API's authorization server. A second demo relays a WAG the agent already holds, with `oauthTokenExchange`. Both run locally against an independent WAG library.
* [traffic-jwt-sign](traffic-jwt-sign/README.md): sign a short-lived JWT with a private key on every backend request, for upstreams like the Snowflake SQL API that require keypair JWTs instead of static credentials.
* [traffic-oidc](traffic-oidc/README.md): use the built-in `oidc` browser auth flow with a local Keycloak issuer.
* [traffic-oauth2-proxy](traffic-oauth2-proxy/README.md): integrate with an external `oauth2-proxy` deployment.
* [fault-injection](fault-injection/README.md): inject synthetic latency and aborts into a subset of traffic for fault-injection testing.
* [traffic-compression](traffic-compression/README.md): compress responses and decompress request bodies.
* [traffic-ratelimiting-local](traffic-ratelimiting-local/README.md): apply local rate limiting to HTTP traffic.
* [traffic-ratelimiting-global](traffic-ratelimiting-global/README.md): apply global rate limiting with Envoy's ratelimit service.
* [traffic-tailscale-auth](traffic-tailscale-auth/README.md): authenticate HTTP requests with Tailscale identity headers.
* [traffic-spiffe](traffic-spiffe/README.md): source the gateway's mTLS identity from the local SPIFFE Workload API, for both serving and upstream connections.
* [traffic-unified-gateway](traffic-unified-gateway/README.md): expose LLM, MCP, and the UI on one shared gateway listener.

### Client management

* [microsoft-intune](microsoft-intune/README.md): verify Intune-managed Codex
  and Claude Desktop configuration, and report custom compliance for both
  clients on macOS and Windows.
