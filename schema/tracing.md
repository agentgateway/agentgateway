# Trace span attributes

Attributes on the request span with `otelAttributeNames: latest`. An attribute is set only when the request has a value for it. The legacy name is emitted with `otelAttributeNames: legacy`, the default, and both with `duplicate`.

## Common

| Attribute | Legacy name | Condition |
| --- | --- | --- |
| `agentgateway.group` | — | — |
| `agentgateway.session` | — | — |
| `agentgateway.user` | — | — |
| `agw.connection.id` | `connection.id` | Debug logging is enabled for the `request` target. |
| `agw.endpoint` | `endpoint` | — |
| `agw.gateway` | `gateway` | — |
| `agw.inferencepool.selected_endpoint` | `inferencepool.selected_endpoint` | — |
| `agw.jwt.sub` | `jwt.sub` | — |
| `agw.listener` | `listener` | — |
| `agw.protocol` | `protocol` | — |
| `agw.reason` | `reason` | — |
| `agw.request.id` | `request.id` | Debug logging is enabled for the `request` target. |
| `agw.retry.attempt` | `retry.attempt` | — |
| `agw.route` | `route` | — |
| `agw.route_rule` | `route_rule` | — |
| `agw.src.identity` | `src.identity` | — |
| `client.address` | — | — |
| `error.type` | — | — |
| `http.request.method` | — | — |
| `http.response.status_code` | — | — |
| `network.protocol.version` | — | — |
| `rpc.status_code` | `grpc.status` | — |
| `rpc.system.name` | — | — |
| `server.address` | — | — |
| `server.port` | — | — |
| `url.path` | — | — |
| `url.query` | — | — |
| `url.scheme` | — | — |

## LLM

| Attribute | Legacy name | Condition |
| --- | --- | --- |
| `agw.ai.guardrails` | — | — |
| `agw.ai.original_model` | — | — |
| `agw.ai.time_per_output_token` | — | — |
| `agw.ai.time_to_first_token` | — | — |
| `agw.ai.usage.audio_seconds` | `gen_ai.usage.audio_seconds` | — |
| `agw.ai.usage.cost.audio_duration` | — | — |
| `agw.ai.usage.cost.cache_read` | — | — |
| `agw.ai.usage.cost.cache_write` | — | — |
| `agw.ai.usage.cost.cache_write_details.12h` | — | — |
| `agw.ai.usage.cost.cache_write_details.1h` | — | — |
| `agw.ai.usage.cost.input` | — | — |
| `agw.ai.usage.cost.input_audio` | — | — |
| `agw.ai.usage.cost.output` | — | — |
| `agw.ai.usage.cost.output_audio` | — | — |
| `agw.ai.usage.cost.pages` | — | — |
| `agw.ai.usage.cost.reasoning` | — | — |
| `agw.ai.usage.cost.total` | — | — |
| `gen_ai.embeddings.dimension.count` | — | — |
| `gen_ai.operation.name` | — | — |
| `gen_ai.provider.name` | — | — |
| `gen_ai.request.encoding_formats` | — | — |
| `gen_ai.request.frequency_penalty` | — | — |
| `gen_ai.request.max_tokens` | — | — |
| `gen_ai.request.model` | — | — |
| `gen_ai.request.presence_penalty` | — | — |
| `gen_ai.request.reasoning.level` | — | — |
| `gen_ai.request.seed` | — | — |
| `gen_ai.request.temperature` | — | — |
| `gen_ai.request.top_p` | — | — |
| `gen_ai.response.finish_reasons` | — | — |
| `gen_ai.response.id` | — | — |
| `gen_ai.response.model` | — | — |
| `gen_ai.response.service_tier` | — | — |
| `gen_ai.usage.audio.input_tokens` | `gen_ai.usage.input_audio_tokens` | — |
| `gen_ai.usage.audio.output_tokens` | `gen_ai.usage.output_audio_tokens` | — |
| `gen_ai.usage.cache_read.input_tokens` | — | — |
| `gen_ai.usage.cache_write.input_tokens` | `gen_ai.usage.cache_creation.input_tokens` | — |
| `gen_ai.usage.image.output_tokens` | `gen_ai.usage.output_image_tokens` | — |
| `gen_ai.usage.input_tokens` | — | — |
| `gen_ai.usage.output_tokens` | — | — |
| `gen_ai.usage.reasoning.output_tokens` | `gen_ai.usage.reasoning_tokens` | — |

## MCP

| Attribute | Legacy name | Condition |
| --- | --- | --- |
| `agw.mcp.error.code` | `mcp.error.code` | — |
| `agw.mcp.error.message` | `mcp.error.message` | — |
| `agw.mcp.resource.type` | `mcp.resource.type` | — |
| `agw.mcp.target` | `mcp.target` | — |
| `gen_ai.prompt.name` | — | — |
| `gen_ai.tool.name` | — | — |
| `mcp.method.name` | — | — |
| `mcp.resource.uri` | — | — |
| `mcp.session.id` | — | — |

## A2A

| Attribute | Legacy name | Condition |
| --- | --- | --- |
| `a2a.method.name` | `a2a.method` | — |
| `a2a.task.state` | — | — |
| `agw.a2a.response.error_code` | `a2a.response.error_code` | — |
| `agw.a2a.response.outcome` | `a2a.response.outcome` | — |
| `agw.a2a.result.kind` | `a2a.result.kind` | — |
| `gen_ai.conversation.id` | `a2a.context.id` | — |

## Substrate

| Attribute | Legacy name | Condition |
| --- | --- | --- |
| `ate.actor.name` | — | — |
| `ate.actor.uid` | — | — |
| `ate.atespace` | — | — |
| `ate.router.resume` | — | — |
| `ate.router.route.duration` | — | — |
