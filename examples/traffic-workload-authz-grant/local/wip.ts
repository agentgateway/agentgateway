#!/usr/bin/env -S bun run --install=force
// The agent platform's Workload Identity Provider (WIP), on :8701.
//
// It trades a workload's own credential for a Workload Authorization Grant with RFC 8693 token
// exchange. The WAG draft leaves how a workload gets its grant to the platform; token exchange
// is the option it registers `urn:ietf:params:oauth:token-type:wag` for. Signing uses
// @agentregistrar/wag; the exchange endpoint around it is the platform's own policy.
//
// It also stands in for the kubelet / SPIRE agent: POST /workload-credential hands out a
// short-lived JWT (a JWT-SVID stand-in) that names the workload by SPIFFE ID.
import {
  TOKEN_EXCHANGE_GRANT_TYPE,
  WAG_TOKEN_TYPE,
  decodeCompactJws,
  generateWagKeyPair,
  signCompactJws,
  signWagToken,
  verifyJwsSignature,
} from "@agentregistrar/wag@0.2.0";

const PORT = 8701;
const ISSUER = `http://localhost:${PORT}`;
// The platform's own workload identity: who signs workload credentials, and for which trust domain.
const CLUSTER_ISSUER = "https://cluster.acme.example";
const TRUST_DOMAIN = "spiffe://acme.example";
// Authorization servers this platform issues WAGs for (the WAG's `aud`). :8799 stands for another
// API's authorization server; nothing runs there. The relay demo uses it to show a WAG that was
// issued for a different authorization server.
const AUTHORIZATION_SERVERS = ["http://localhost:8702", "http://localhost:8799"];
const WAG_TTL_SECONDS = 60;
const JWT_TOKEN_TYPE = "urn:ietf:params:oauth:token-type:jwt";

const wipKey = await generateWagKeyPair("ES256");
const clusterKey = await generateWagKeyPair("ES256");
// Signs credentials the platform does not trust, to show the WIP rejecting them.
const strangerKey = await generateWagKeyPair("ES256");

const now = () => Math.floor(Date.now() / 1000);

function oauthError(error: string, description: string): Response {
  return Response.json({ error, error_description: description }, { status: 400 });
}

async function issueWorkloadCredential(form: URLSearchParams): Promise<Response> {
  const workload = form.get("workload") ?? "default";
  const ttl = Number(form.get("ttl") ?? 300);
  const key = form.get("forge") ? strangerKey : clusterKey;
  const iat = now();
  const credential = await signCompactJws({
    alg: "ES256",
    key: key.privateKey,
    kid: key.kid,
    typ: "JWT",
    claims: {
      iss: CLUSTER_ISSUER,
      sub: `${TRUST_DOMAIN}/ns/agents/sa/${workload}`,
      aud: ISSUER,
      iat,
      exp: iat + ttl,
    },
  });
  return new Response(credential, { headers: { "content-type": "text/plain" } });
}

// Verifies the workload credential and returns its SPIFFE ID, or an error description.
async function verifyWorkloadCredential(token: string): Promise<{ sub: string } | { error: string }> {
  let decoded;
  try {
    decoded = decodeCompactJws(token, ["ES256"]);
  } catch (err) {
    return { error: `malformed subject_token: ${(err as Error).message}` };
  }
  if (decoded.header.kid !== clusterKey.kid || !(await verifyJwsSignature(decoded, clusterKey.publicJwk))) {
    return { error: "subject_token is not signed by this platform" };
  }
  const { iss, sub, aud, exp } = decoded.payload;
  if (iss !== CLUSTER_ISSUER) return { error: "subject_token issuer is not trusted" };
  if (aud !== ISSUER) return { error: "subject_token audience is not this WIP" };
  if (typeof exp !== "number" || exp <= now()) return { error: "subject_token is expired" };
  if (typeof sub !== "string" || !sub.startsWith(`${TRUST_DOMAIN}/`)) {
    return { error: "subject_token subject is outside the trust domain" };
  }
  return { sub };
}

async function tokenExchange(form: URLSearchParams): Promise<Response> {
  if (form.get("grant_type") !== TOKEN_EXCHANGE_GRANT_TYPE) {
    return oauthError("unsupported_grant_type", "only RFC 8693 token exchange is supported");
  }
  if (form.get("requested_token_type") !== WAG_TOKEN_TYPE) {
    return oauthError("invalid_request", `requested_token_type must be ${WAG_TOKEN_TYPE}`);
  }
  if (form.get("subject_token_type") !== JWT_TOKEN_TYPE) {
    return oauthError("invalid_request", `subject_token_type must be ${JWT_TOKEN_TYPE}`);
  }
  const audience = form.get("audience") ?? "";
  if (!AUTHORIZATION_SERVERS.includes(audience)) {
    return oauthError("invalid_target", `this platform does not issue grants for audience ${JSON.stringify(audience)}`);
  }
  const workload = await verifyWorkloadCredential(form.get("subject_token") ?? "");
  if ("error" in workload) {
    console.log(`[wip] rejected: ${workload.error}`);
    return oauthError("invalid_grant", workload.error);
  }

  const scope = form.get("scope")?.split(" ").filter(Boolean);
  const wag = await signWagToken({
    issuer: ISSUER,
    subject: workload.sub,
    audience,
    key: wipKey.privateKey,
    kid: wipKey.kid,
    ttlSeconds: WAG_TTL_SECONDS,
    ...(scope?.length ? { scope } : {}),
    allowInsecureLocalhost: true,
  });
  console.log(`[wip] issued a WAG for ${workload.sub}, aud=${audience}, scope=${scope?.join(" ") ?? ""}`);
  return Response.json(
    {
      access_token: wag,
      issued_token_type: WAG_TOKEN_TYPE,
      token_type: "N_A",
      expires_in: WAG_TTL_SECONDS,
    },
    { headers: { "cache-control": "no-store" } },
  );
}

Bun.serve({
  hostname: "127.0.0.1",
  port: PORT,
  async fetch(request) {
    const { pathname } = new URL(request.url);
    if (request.method === "GET" && pathname === "/.well-known/oauth-authorization-server") {
      return Response.json({
        issuer: ISSUER,
        token_endpoint: `${ISSUER}/token`,
        jwks_uri: `${ISSUER}/jwks.json`,
        grant_types_supported: [TOKEN_EXCHANGE_GRANT_TYPE],
      });
    }
    if (request.method === "GET" && pathname === "/jwks.json") {
      return Response.json({ keys: [wipKey.publicJwk] });
    }
    if (request.method === "POST" && pathname === "/token") {
      return tokenExchange(new URLSearchParams(await request.text()));
    }
    if (request.method === "POST" && pathname === "/workload-credential") {
      return issueWorkloadCredential(new URLSearchParams(await request.text()));
    }
    return new Response("Not found", { status: 404 });
  },
});

console.log(`Workload Identity Provider listening on ${ISSUER}`);
