#!/usr/bin/env bash
# Drives every scenario of the local WAG demo and checks the result.
# Needs the services (start.ts: :8701, :8702, :8703) and the gateway (:3040) running.
set -uo pipefail

WIP=${WIP:-http://localhost:8701}
AS=${AS:-http://localhost:8702}
API=${API:-http://localhost:8703}
GW=${GW:-http://localhost:3040}
JWT_BEARER=urn:ietf:params:oauth:grant-type:jwt-bearer
TOKEN_EXCHANGE=urn:ietf:params:oauth:grant-type:token-exchange

pass=0 fail=0
BODY=$(mktemp); trap 'rm -f "$BODY"' EXIT
# credential <workload> [extra curl args] -> a workload credential (the kubelet / SPIRE stand-in)
credential() { local w=$1; shift; curl -s "$WIP/workload-credential" -d "workload=$w" "$@"; }
# call <path> [credential] -> prints the HTTP status; the body goes to $BODY
call() {
  if [ -n "${2:-}" ]; then
    curl -s -o "$BODY" -w '%{http_code}' "$GW$1" -H "Authorization: Bearer $2"
  else
    curl -s -o "$BODY" -w '%{http_code}' "$GW$1"
  fi
}
exchanges_for() { curl -s "$AS/agents" | jq --arg s "$1" '[.[] | select(.sub==$s)][0].exchanges // 0'; }
# wag_for <credential> -> a WAG straight from the WIP, for the authorization-server checks
wag_for() {
  curl -s "$WIP/token" -d "grant_type=$TOKEN_EXCHANGE" --data-urlencode "subject_token=$1" \
    -d subject_token_type=urn:ietf:params:oauth:token-type:jwt \
    -d requested_token_type=urn:ietf:params:oauth:token-type:wag \
    -d "audience=$AS" -d scope=tickets:read | jq -r .access_token
}
# present <wag> [extra curl args] -> the authorization server's JSON response
present() { local wag=$1; shift; curl -s "$AS/token" -d "grant_type=$JWT_BEARER" --data-urlencode "assertion=$wag" "$@"; }
check() { # check <name> <expected> <actual>
  if [ "$2" = "$3" ]; then echo "  ✓ $1 ($3)"; pass=$((pass + 1));
  else echo "  ✗ $1: expected $2, got $3"; fail=$((fail + 1)); fi
}

SPIFFE=spiffe://acme.example/ns/agents/sa/report-builder
CRED=$(credential report-builder)

echo "1. A workload calls the API through the gateway with its own credential"
before=$(exchanges_for "$SPIFFE")
check "gateway returns" 200 "$(call /tickets "$CRED")"
check "access token subject names the workload" true "$(jq -r '.token.sub | endswith("report-builder")' "$BODY")"
check "access token audience" "$API" "$(jq -r .token.aud "$BODY")"
check "access token scope (asserted by the WIP)" tickets:read "$(jq -r .token.scope "$BODY")"
check "credential not forwarded upstream" false "$(jq -r --arg c "$CRED" '.headers.authorization | contains($c)' "$BODY")"

echo "2. The same credential again is served from the gateway cache"
check "gateway returns" 200 "$(call /tickets "$CRED")"
check "exchanges at the authorization server for both calls" $((before + 1)) "$(exchanges_for "$SPIFFE")"

echo "3. A brand-new workload works with no registration at the authorization server"
check "gateway returns" 200 "$(call /tickets "$(credential ticket-triager)")"
check "authorization server has seen it" true \
  "$(curl -s "$AS/agents" | jq 'any(.sub=="spiffe://acme.example/ns/agents/sa/ticket-triager")')"

echo "4. Rejected before anything reaches the authorization server"
check "no credential (gateway)" 400 "$(call /tickets)"
check "expired credential (gateway)" 401 "$(call /tickets "$(credential x -d ttl=-60)")"
check "credential the platform did not sign (WIP)" 400 "$(call /tickets "$(credential x -d forge=1)")"

echo "5. Rejected by the authorization server: the gateway answers 502, since the workload's credential was fine"
check "access token for an API it does not serve" 502 "$(call /wrong-resource/tickets "$CRED")"

echo "6. What the authorization server enforces on a WAG (sent to it directly)"
WAG=$(wag_for "$(credential direct-check)")
check "first presentation" Bearer "$(present "$WAG" -d "resource=$API" | jq -r .token_type)"
check "same WAG again is a replay" invalid_grant "$(present "$WAG" -d "resource=$API" | jq -r .error)"
check "no resource" invalid_target "$(present "$(wag_for "$CRED")" | jq -r .error)"
check "scope beyond the grant" invalid_scope \
  "$(present "$(wag_for "$CRED")" -d "resource=$API" -d scope=tickets:write | jq -r .error)"

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
