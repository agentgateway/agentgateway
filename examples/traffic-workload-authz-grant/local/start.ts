#!/usr/bin/env -S bun run --install=force
// Starts the Workload Identity Provider, the authorization server and the API in one process.
await import("./wip.ts");
await import("./authorization-server.ts");
await import("./api.ts");
