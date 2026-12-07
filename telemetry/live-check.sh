#!/usr/bin/env bash

# Checks the span attributes in schema/tracing.json against the semantic conventions pinned in
# telemetry/registry, and lists the violations. Regenerate the file with `make generate-schema`.
# Attributes in agentgateway's own namespaces are not in any upstream registry, so they are skipped.

set -o errexit -o nounset -o pipefail

ROOT="$(git rev-parse --show-toplevel)"
cd "${ROOT}"

OUT=target/live-check
rm -rf "${OUT}"
mkdir -p "${OUT}"

telemetry/weaver.sh registry live-check -r telemetry/registry --v2 \
  --config telemetry/live-check.toml \
  --input-source schema/tracing.json --input-format json \
  --format json --output "${OUT}" >"${OUT}/weaver.log" 2>&1 || {
  cat "${OUT}/weaver.log" >&2
  exit 1
}

jq -r '
  [.. | objects | select(has("all_advice")) | .all_advice[]
    | select(.level == "violation")
    | select(.context.attribute_key // "" | test("^(agw|agentgateway)\\.") | not)]
  | "violations: \(length)",
    (sort_by(.id, .message)[] | "  \(.id): \(.message)")
' "${OUT}/live_check.json"
