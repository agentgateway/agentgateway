#!/usr/bin/env bash

# Checks the span attributes in schema/tracing.json against the semantic conventions pinned in
# telemetry/registry, and fails on violations missing from telemetry/live-check-allowlist.txt.
# Regenerate the file with `make generate-schema`.
# Attributes in agentgateway's own namespaces are not in any upstream registry, so they are skipped.

set -o errexit -o nounset -o pipefail

ROOT="$(git rev-parse --show-toplevel)"
cd "${ROOT}"

ALLOWLIST=telemetry/live-check-allowlist.txt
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

jq -r --rawfile allowlist "${ALLOWLIST}" '
  [$allowlist | splits("\n") | select(test("^(#|$)") | not)] as $allowed
  | [.. | objects | select(has("all_advice")) | .all_advice[]
    | select(.level == "violation")
    | select(.context.attribute_key // "" | test("^(agw|agentgateway)\\.") | not)
    | {key: "\(.id) \(.context.attribute_key // "")", message: (.message | gsub("\\s+"; " "))}]
  | unique_by(.key) as $violations
  | [$violations[] | select(.key | IN($allowed[]) | not)] as $new
  | ($allowed - [$violations[].key]) as $fixed
  | "violations: \($violations | length), allowlisted: \($allowed | length)",
    if $new != [] then "New violations. Fix them, or add them to the allowlist if they are false positives:", "  \($new[] | "\(.key): \(.message)")" else empty end,
    if $fixed != [] then "No longer reported. Remove them from the allowlist:", "  \($fixed[])" else empty end,
    if $new + $fixed != [] then "" | halt_error(1) else empty end
' "${OUT}/live_check.json"
