#!/usr/bin/env -S bun run --install=force
// The protected API, on :8703. It accepts only access tokens from the authorization server
// (RFC 9068 at+jwt, audience = this API, scope tickets:read), verified with @agentregistrar/wag,
// and echoes the verified token and the request headers it received.
import { createAccessTokenVerifier } from "@agentregistrar/wag@0.2.0";

const PORT = 8703;
const API = `http://localhost:${PORT}`;
const AUTHORIZATION_SERVER = "http://localhost:8702";

const verifier = createAccessTokenVerifier({
  expectedIssuer: AUTHORIZATION_SERVER,
  expectedAudience: API,
  jwksUri: `${AUTHORIZATION_SERVER}/jwks.json`,
  requiredScopes: ["tickets:read"],
  allowInsecureLocalhost: true,
});

Bun.serve({
  hostname: "127.0.0.1",
  port: PORT,
  async fetch(request) {
    const result = await verifier.verifyRequest(request);
    if (!result.ok) return result.response;
    return Response.json({
      token: result.accessToken.claims,
      headers: Object.fromEntries(request.headers),
    });
  },
});

console.log(`API listening on ${API}`);
