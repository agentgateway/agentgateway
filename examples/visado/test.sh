#!/usr/bin/env bash
set -euo pipefail

GW=http://localhost:3000
TOKEN_URL=http://localhost:8180/realms/agents/protocol/openid-connect/token

token() {
  curl -fsS -d grant_type=client_credentials -u agent-a:agent-a-example-secret "$@" "$TOKEN_URL" | jq -er .access_token
}

payload() {
  local p
  p=$(cut -d. -f2 <<<"$1" | tr '_-' '/+')
  while (( ${#p} % 4 )); do p+='='; done
  base64 -d <<<"$p" | jq .
}

check() {
  local want=$1 name=$2 got
  shift 2
  got=$(curl -s -o /dev/null -w '%{http_code}' "$@")
  if [ "$got" = "$want" ]; then echo "ok    $got  $name"; else echo "FAIL  $got (want $want)  $name"; exit 1; fi
}

read_token=$(token)
write_token=$(token -d scope=tickets.write)

txn=$(curl -fsS -H "Authorization: Bearer $read_token" "$GW/tickets" | jq -er '.headers["txn-token"]')
payload "$txn"

check 200 "GET /tickets, tickets.read" -H "Authorization: Bearer $read_token" "$GW/tickets"
check 403 "POST /tickets, tickets.read" -X POST -H "Authorization: Bearer $read_token" "$GW/tickets"
check 200 "POST /tickets, tickets.write" -X POST -H "Authorization: Bearer $write_token" "$GW/tickets"
check 401 "GET /tickets, no token" "$GW/tickets"
check 200 "tools/call read_file" -X POST \
  -H "Authorization: Bearer $read_token" \
  -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"/data/report.pdf"}}}' \
  "$GW/mcp"
