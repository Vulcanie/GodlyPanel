---
tags: [adr, rust, auth]
status: accepted
stage: S3
---
# ADR-010 Trusted identity forwarding

## Problem
`godlyd` owns sign-in and sessions, but Node still serves most `/api` routes during S3-S8. Node keeps sessions in memory (loaded from `state/sessions.json` only at init), so a session created by Rust is unknown to Node, and Node-proxied routes would answer 401.

## Decision
- `godlyd` authenticates every request (cookie -> JWT -> user -> session, same rules as Node `attachUser`).
- When proxying, it strips any inbound `x-gp-*` identity headers, then adds `x-gp-identity` (JSON: id, username, role, servers, serverRoles, sid) and `x-gp-proxy-key` (random per-install secret from `secrets.json`, field `proxyKey`).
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

## Addenda (S3 wave 5)
- `godlyd` also strips the `gp_session` cookie from proxied requests, so Node never sees a token it cannot check.
- Sign-ins that Node creates (`POST /api/setup/admin`, `POST /api/auth/join`): Node answers as usual, and `godlyd` then reads the new account from `users.json`, issues its own session and replaces any `gp_session` cookie in the answer (`routes::setup_gate`).
- Shared files: each side re-reads `users.json` when its size or modified time changes before reading or changing it, so neither overwrites the other's edit. Node does so only when `GP_TRUSTED_PROXY=1`.
- Live streams: Node watches `state/sessions.json` once a second and closes streams whose sign-in is gone.
- Known limits: the community listener (separate port, Node only) is not behind the daemon; Rust-written audit lines do not push live to open activity pages until the SSE hub is ported.
