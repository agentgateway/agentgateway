# Native Gemini Developer API embedding routes

[config.yaml](config.yaml) · `alias` → `gemini-embedding-2`

## Terminal 1 · `cargo build --locked -p agentgateway-app`

```bash
./target/debug/agentgateway -c "$(cat examples/llm-gemini-embeddings/config.yaml)"
```

## Terminal 2 · Bash / Zsh · `curl` · `jq`

### Empty batch request · HTTP 400

```bash
cd examples/llm-gemini-embeddings
curl -sS -i --noproxy '*' http://127.0.0.1:4000/v1beta/models/alias:batchEmbedContents \
  -H 'Content-Type: application/json' -d '{"requests":[]}'
```

### Gemini Developer API · [API pricing](https://ai.google.dev/gemini-api/docs/pricing)

`x-goog-api-key` → `generativelanguage.googleapis.com`

```bash
read -rs GEMINI_API_KEY
```

### [Single Embedding Request](single.json)

```bash
curl -sS --noproxy '*' http://127.0.0.1:4000/v1beta/models/alias:embedContent \
  -H 'Content-Type: application/json' -H @- --data-binary @single.json \
  <<<"x-goog-api-key: $GEMINI_API_KEY" | jq '.error // (.embedding.values | length)'
```

`embedding.values` → `3072`

### [Synchronous Batch Embedding Request](batch.json)

```bash
curl -sS --noproxy '*' http://127.0.0.1:4000/v1beta/models/alias:batchEmbedContents \
  -H 'Content-Type: application/json' -H @- --data-binary @batch.json \
  <<<"x-goog-api-key: $GEMINI_API_KEY" | jq '.error // [.embeddings[].values | length]'
unset GEMINI_API_KEY
```

`embeddings[].values` → `[3072, 3072]`

During the rewriting process, the original request's query parameters, text content, input order, and individual sub-request parameters (such as `outputDimensionality`) are preserved.

`models/alias` → `models/gemini-embedding-2`

## Compatibility Impact

| API Version | Request Path |
| --- | --- |
| `v1` | `/v1/models/{model}:embedContent` |
| `v1` | `/v1/models/{model}:batchEmbedContents` |
| `v1beta` | `/v1beta/models/{model}:embedContent` |
| `v1beta` | `/v1beta/models/{model}:batchEmbedContents` |

- Each individual request must contain a `content` object.
- The `model` field may be omitted from the body of an individual request.
- If a model is specified in the body, it must match the model specified in the URL path.
- A batch request must contain a non-empty `requests` array.
- Each sub-request must include its corresponding model resource name and a `content` object.
- All sub-requests within a single batch must use the same model.

Requests that fail to meet these requirements will trigger an explicit HTTP 400 error before any forwarding takes place.

This change also applies to fixed AI backends explicitly configured with `Detect`.

For batch tasks involving different models, clients should split the requests by model and submit them separately.
