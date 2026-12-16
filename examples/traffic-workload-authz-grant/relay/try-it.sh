#!/usr/bin/env bash
# Drives every scenario of the WAG relay demo and checks the result.
# Needs the services (../local/start.ts: :8701, :8702, :8703) and the gateway (:3041) running.
set -uo pipefail

WIP=${WIP:-http://localhost:8701}
AS=${AS:-http://localhost:8702}
API=${API:-http://localhost:8703}
GW=${GW:-http://localhost:3041}
JWT_BEARER=urn:ietf:params:oauth:grant-type:jwt-bearer
TOKEN_EXCHANGE=urn:ietf:params:oauth:grant-type:token-exchange

pass=0 fail=0
BODY=$(mktemp); trap 'rm -f "$BODY"' EXIT
# credential <workload> -> a workload credential (the kubelet / SPIRE stand-in)
credential() { curl -s "$WIP/workload-credential" -d "workload=$1"; }
# wag <workload> [audience] -> the agent gets a WAG from the WIP itself, for an authorization server
wag() {
  curl -s "$WIP/token" -d "grant_type=$TOKEN_EXCHANGE" --data-urlencode "subject_token=$(credential "$1")" \
    -d subject_token_type=urn:ietf:params:oauth:token-type:jwt \
    -d requested_token_type=urn:ietf:params:oauth:token-type:wag \
    -d "audience=${2:-$AS}" -d scope=tickets:read | jq -r .access_token
}
# call <path> [token] -> prints the HTTP status; the body goes to $BODY
call() {
  if [ -n "${2:-}" ]; then
    curl -s -o "$BODY" -w '%{http_code}' "$GW$1" -H "Authorization: Bearer $2"
  else
    curl -s -o "$BODY" -w '%{http_code}' "$GW$1"
  fi
}
exchanges_for() { curl -s "$AS/agents" | jq --arg s "$1" '[.[] | select(.sub==$s)][0].exchanges // 0'; }
b64url_decode() {
  local s; s=$(printf '%s' "$1" | tr '_-' '/+')
  while [ $((${#s} % 4)) -ne 0 ]; do s="$s="; done
  printf '%s' "$s" | base64 -d
}
b64url_encode() { base64 | tr '+/' '-_' | tr -d '=\n'; }
# tamper <wag> -> the same WAG with a different sub; the WIP's signature no longer matches
tamper() {
  local h p s
  IFS=. read -r h p s <<<"$1"
  p=$(b64url_decode "$p" | jq -c '.sub = "spiffe://acme.example/ns/agents/sa/admin"' | b64url_encode)
  printf '%s.%s.%s' "$h" "$p" "$s"
}
check() { # check <name> <expected> <actual>
  if [ "$2" = "$3" ]; then echo "  ✓ $1 ($3)"; pass=$((pass + 1));
  else echo "  ✗ $1: expected $2, got $3"; fail=$((fail + 1)); fi
}

SPIFFE=spiffe://acme.example/ns/agents/sa/relay-agent

echo "1. The agent gets a WAG for the authorization server and calls the API through the gateway"
WAG=$(wag relay-agent)
before=$(exchanges_for "$SPIFFE")
check "gateway returns" 200 "$(call /tickets "$WAG")"
check "access token subject names the workload" true "$(jq -r '.token.sub | endswith("relay-agent")' "$BODY")"
check "access token audience" "$API" "$(jq -r .token.aud "$BODY")"
check "access token scope" tickets:read "$(jq -r .token.scope "$BODY")"
check "WAG not forwarded upstream" false "$(jq -r --arg w "$WAG" '.headers.authorization | contains($w)' "$BODY")"

echo "2. The same WAG again is served from the gateway cache"
check "gateway returns" 200 "$(call /tickets "$WAG")"
check "exchanges at the authorization server for both calls" $((before + 1)) "$(exchanges_for "$SPIFFE")"

echo "3. A new WAG per request gets no cache benefit: each one is exchanged"
check "gateway returns" 200 "$(call /tickets "$(wag relay-agent)")"
check "exchanges at the authorization server" $((before + 2)) "$(exchanges_for "$SPIFFE")"

echo "4. A WAG the gateway has not cached but the authorization server has already seen is a replay"
SPENT=$(wag relay-agent)
curl -s "$AS/token" -d "grant_type=$JWT_BEARER" --data-urlencode "assertion=$SPENT" -d "resource=$API" >/dev/null
check "gateway returns" 400 "$(call /tickets "$SPENT")"

echo "5. The gateway forwards what it is given; the authorization server rejects it, and the gateway answers 400"
check "no token (gateway, before any exchange)" 400 "$(call /tickets)"
check "WAG with a changed sub (bad signature)" 400 "$(call /tickets "$(tamper "$(wag relay-agent)")")"
check "WAG issued for another authorization server (aud)" 400 "$(call /tickets "$(wag relay-agent http://localhost:8799)")"
check "workload credential instead of a WAG (issuer)" 400 "$(call /tickets "$(credential relay-agent)")"
check "access token for an API it does not serve (resource)" 400 "$(call /wrong-resource/tickets "$(wag relay-agent)")"

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
