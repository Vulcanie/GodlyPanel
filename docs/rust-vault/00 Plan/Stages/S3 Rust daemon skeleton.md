---
tags: [stage, rust]
stage: S3
size: L
depends: [S0]
status: in-progress
---
# S3 Rust daemon skeleton

**Goal:** `godlyd` runs, serves HTTP on the public port, owns auth/users/settings/static UI/activity/SSE, and reverse-proxies everything else to Node. First real Rust in production.

## Scope
- Crates: `gp-core` (config, errors, ids, time), `gp-store` (atomic JSON, data dir, file locks), `gp-auth` (users, bcrypt, JWT, sessions, login limiter, setup flow), `gp-api` (router, middleware: sameOrigin, lanOnly, security headers, rate limits, error shape), `godlyd` binary.
- Reverse proxy to Node incl. SSE and websocket/upgrade passthrough, streaming bodies, large uploads (multer replacement later).
- SSE hub in Rust; Node events consumed via an internal stream and re-emitted.
- Static UI serving (`dist/`), SPA fallback.
- Activity log, audit trail, settings, users/permissions routes ported.
- Shared secrets and session store compatible with Node (same files, same JWT secret, bcrypt hashes) so a user can swap binaries ([[ADR-007 Data compatibility]]).
- `godlyctl` CLI: version, config check, hash-password.

## Exit criteria
- Contract tests for owned routes pass against `godlyd`; everything else passes through the proxy unchanged (full API suite green with `GP_TARGET=rust`).
- Node and Rust can be swapped without data conversion.
- p99 overhead of the proxy < 5 ms on loopback.

## Risks
Dual-writer file conflicts, SSE ordering, JWT claim compatibility. [[Risk Register]] R-02.

## Inventory findings (from [[http-surface-util-config]])
- 220 routes in total (195 panel, 25 on the separate community listener; see docs/contract/routes.md). Port order follows the route table.
- Middleware mount order lives in `app.js`, not `index.js`; reproduce it exactly (see the Middleware section).
- Five route-guard permission names are absent from the permission catalog, making those routes admin-only; keep that behaviour at first and flag it for a decision.

## Progress
- **Wave 1 (`acab226`)**: `gp-core` config/paths/error, `gp-store` atomic JSON + lock, `gp-api` LAN gate / same-origin / security headers.
- **Wave 2**: streaming reverse proxy (SSE, upgrade tunnel, hop-by-hop stripping, 502 on backend down), static UI + SPA fallback, `router::build_app`, real `godlyd` entry point, `godlyctl version|config check`. 96 Rust tests green; fmt/clippy `-D warnings` clean.
- Live smoke: Node on `GP_UPSTREAM`, `godlyd` in front. `/api/*` passes through with one set of security headers, cross-site POST gets 403, non-API paths hit the UI fallback.
- **Remaining**: `gp-auth` (users, bcrypt, JWT, sessions, limiter), owned routes (auth, users, settings, activity, SSE hub, `GET /api/platform`), `godlyctl hash-password`, `GP_TARGET=rust` full-suite run, p99 proxy overhead benchmark.

## Deviations / notes
- New env var `GP_UPSTREAM` (default `127.0.0.1:8766`): where Node listens when `godlyd` owns the public port.
- `godlyd` has no built-in UI dir default (Node used `<repo>/ui/build`). Set `GHP_UI_DIR` until packaging in S9 decides the layout.
- **Open decision**: route guards reference five permission names missing from the catalog (`backup.restore`, `backup.delete`, `backup.settings`, `schedules.manage`, `server.options`), so those routes are admin-only today. Port as-is or add them to the catalog?
