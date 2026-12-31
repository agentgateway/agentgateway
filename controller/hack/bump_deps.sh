#!/usr/bin/env bash
set -euo pipefail
[ $# -eq 2 ] || { echo "usage: $0 {gie|gtw} REF" >&2; exit 2; }
cd "$(dirname "${BASH_SOURCE[0]}")/.."
case "$1" in
  gtw) kubectl kustomize "https://github.com/kubernetes-sigs/gateway-api/config/crd/experimental?ref=$2" > pkg/kgateway/crds/gateway-crds.yaml ;;
  gie)
    module=sigs.k8s.io/gateway-api-inference-extension
    version=$(go list -m -f '{{.Version}}' "$module@$2")
    # Istio requires a tagged GIE release, which outranks main's v0 pseudo-versions.
    if [[ $version == v0.0.0-* ]]; then
      go mod edit -replace="$module=$module@$version"
    else
      go mod edit -dropreplace="$module"
      go get "$module@$version"
    fi
    go mod tidy
    ;;
  *) echo "usage: $0 {gie|gtw} REF" >&2; exit 2 ;;
esac
