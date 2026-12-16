#!/usr/bin/env -S bun run --install=force
// The API's authorization server, on :8702: @agentregistrar/wag's WAG token endpoint.
//
// It has one registration, for the platform's WIP, and nothing per agent. The library verifies
// each WAG (signature from the WIP's published keys, typ, aud, exp, single-use jti, subject
// prefix), checks `resource`, and issues an RFC 9068 at+jwt access token.
import {
  WagVerificationError,
  buildWagAsMetadata,
  createWagTokenEndpoint,
  generateWagKeyPair,
} from "@agentregistrar/wag@0.2.0";

const PORT = 8702;
const ISSUER = `http://localhost:${PORT}`;
const API = "http://localhost:8703";

const key = await generateWagKeyPair("ES256");

// Agents seen so far, keyed by (WIP, sub) as WAG section 4 requires. Shown at GET /agents.
const agents = new Map<string, { iss: string; sub: string; firstSeen: string; exchanges: number }>();

const tokenEndpoint = createWagTokenEndpoint({
  expectedAudience: ISSUER,
  providers: [
    {
      id: "acme-platform",
      issuer: "http://localhost:8701",
      subjectPrefix: "spiffe://acme.example/",
    },
  ],
  allowedResources: [API],
  requireResource: true,
  allowedScopes: ["tickets:read", "tickets:write"],
  authorize: ({ assertion, request }) => {
    // Grant only from the scopes the WAG asserts (WAG section 5.1).
    const beyond = request.requestedScopes.filter((s) => !assertion.scopes.includes(s));
    if (beyond.length > 0) {
      throw new WagVerificationError("invalid_scope", `scope beyond the grant: ${beyond.join(" ")}`);
    }
    const agent = agents.get(assertion.principalKey) ?? {
      iss: assertion.issuer,
      sub: assertion.subject,
      firstSeen: new Date().toISOString(),
      exchanges: 0,
    };
    agent.exchanges += 1;
    agents.set(assertion.principalKey, agent);
  },
  accessTokenSigner: { issuer: ISSUER, key: key.privateKey, kid: key.kid, ttlSeconds: 300 },
  allowInsecureLocalhost: true,
});

Bun.serve({
  hostname: "127.0.0.1",
  port: PORT,
  async fetch(request) {
    const { pathname } = new URL(request.url);
    if (request.method === "GET" && pathname === "/.well-known/oauth-authorization-server") {
      return Response.json(
        buildWagAsMetadata({
          issuer: ISSUER,
          tokenEndpoint: `${ISSUER}/token`,
          jwksUri: `${ISSUER}/jwks.json`,
        }),
      );
    }
    if (request.method === "GET" && pathname === "/jwks.json") {
      return Response.json({ keys: [key.publicJwk] });
    }
    if (request.method === "POST" && pathname === "/token") {
      const response = await tokenEndpoint.handle(request);
      const body = await response.clone().json();
      console.log(
        response.ok
          ? `[authorization-server] issued an access token, scope=${body.scope ?? ""}`
          : `[authorization-server] rejected: ${body.error}: ${body.error_description}`,
      );
      return response;
    }
    if (request.method === "GET" && pathname === "/agents") {
      return Response.json([...agents.values()]);
    }
    return new Response("Not found", { status: 404 });
  },
});

console.log(`Authorization server listening on ${ISSUER}`);
