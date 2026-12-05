#!/bin/sh
set -eu
apk add --no-cache jq >/dev/null

certs=http://keycloak:8080/realms/agents/protocol/openid-connect/certs
for i in $(seq 300); do
  wget -q -O /tmp/certs.json "$certs" 2>/dev/null && break
  [ "$i" = 300 ] && { echo "Keycloak did not come up" >&2; exit 1; }
  sleep 1
done

jq -e '{keys: [.keys[] | select(.use == "sig")]} | select(.keys | length > 0)' \
  /tmp/certs.json > /out/jwks.json.tmp
mv /out/jwks.json.tmp /out/jwks.json
jq -r '.keys[] | "trusting Keycloak key \(.kid) (\(.alg))"' /out/jwks.json
