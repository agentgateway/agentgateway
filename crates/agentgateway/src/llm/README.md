# Agentgateway LLM Functionality

This module builds functionality for handling LLM requests.
This includes support for multiple different types of requests (OpenAI completions, Embeddings, Anthropic messages, etc),
policy and manipulation of these, parsing, and in some cases conversion.

In order to facilitate maximum compatibility (across providers or across versions, as new fields are added),
we use a "passthrough" approach to parsing. Each message includes a final `rest` field that stores all unknown fields:
```rust
#[serde(flatten, default)]
pub rest: serde_json::Value
```
Only fields we specifically operate on (like `model`) need to be included in the type definitions.

However, in some cases having the full typed definitions is useful, such as for conversion from one type to another.
In these, we have additional `typed` variation that we upgrade the passhthrough type to internally.

## API key budget status

When standalone LLM serving is attached to a named gateway (via `llm.gateways`
or the default gateway) and has an `llm.policies.apiKey` policy, clients can read
their own budget status. Use the same credentials as for model requests:

```sh
curl -H "Authorization: Bearer $AGENTGATEWAY_API_KEY" http://localhost:4000/v1/budget
```

If `llm.pathPrefix` is configured, prepend it to `/v1/budget`. The JSON response
includes each of the caller's budgets, its limit and usage (including remaining
balance), and its window timestamps. An authenticated key with no budgets gets an
empty `budgets` array. The endpoint requires a valid key even in optional or
permissive authentication mode, and remains available when the key has exhausted
its budget.
