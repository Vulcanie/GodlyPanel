---
tags: [adr, rust, auth]
status: proposed
stage: S3
---
# ADR-010 Trusted identity forwarding

## Problem
`godlyd` owns sign-in and sessions, but Node still serves most `/api` routes during S3-S8. Node keeps sessions in memory (loaded from `state/sessions.json` only at init), so a session created by Rust is unknown to Node, and Node-proxied routes would answer 401.

## Decision (proposed)
- `godlyd` authenticates every request (cookie -> JWT -> user -> session, same rules as Node `attachUser`).
- When proxying, it strips any inbound `x-gp-*` identity headers, then adds `x-gp-identity` (JSON: id, username, role, servers, serverRoles) and `x-gp-proxy-key` (random per-install secret from `secrets.json`, field `proxyKey`).
- Node, started with `GP_TRUSTED_PROXY=1`, builds `req.user` from `x-gp-identity` only when `x-gp-proxy-key` matches (constant-time) AND the socket is loopback. Otherwise it ignores the headers and uses its own cookie path.
- Node stays directly usable without `godlyd`: with the env var unset, behaviour is unchanged.

## Why
- No shared mutable session state between two processes (ADR-007 one-owner-per-file).
- Node keeps role/permission checks, so no permission logic is duplicated before S9.
- A forged header from the LAN is useless: Node listens on loopback only when behind `godlyd`, and the key is secret.

## Consequences
- Small Node change (`middleware/auth.js`), covered by a unit test.
- Revoking a session in Rust takes effect immediately for all routes.
- Node-owned session routes move to Rust in S3 wave 4; Node's own session store becomes unused under `GP_TRUSTED_PROXY`.
