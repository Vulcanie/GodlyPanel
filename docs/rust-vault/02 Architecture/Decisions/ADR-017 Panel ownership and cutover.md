---
tags: [adr, rust, s9]
status: accepted
stage: S9
---
# ADR-017 Panel ownership and cutover (S9)

## Problem
S3 to S7 moved the process engine, content, backups, scheduler and integrations to `godlyd`, but 142 of the 221 contract routes (and the Node code behind them: settings, accounts admin, status polling, server detail, players, jobs, community, panel updates) were left on Node by design (ADR-011). S9 says "remove Node": that first needs the rest ported.

## Decision
1. **One more flag, `GP_PANEL_OWNER=rust`** (needs `GP_INTEGRATIONS_OWNER=rust`, so all four earlier owners). With it `godlyd` answers every route in `docs/contract/routes.md` and **no Node app runs**: an unknown `/api` path is `404 {"error":"API route not found"}`, `GP_UPSTREAM` is not used, and the test harness (`GP_TARGET=rust` + the five flags) starts only the daemon and seeds `users.json` itself.
2. **Structure.** `gp-api::panel` has one module per area (`accounts`, `settings`, `look`, `status`, `servers`, `players`, `jobs`, `community`, `updates`), each with `routes(host)` and `start(&host)`; the host holds the other owners; areas hand each other values with `PanelHost::provide/get`. Logic that is not HTTP goes in a library crate (existing `gp-*` or a new one).
3. **Behaviour is Node's**, exactly (names, JSON keys and order, codes, limits), pinned by the existing API tests run Node-less. Where Node has a bug that matters, fix it, test it and list it under "Fixes over Node" in this note.
4. **Cutover order.** (a) port the nine areas; (b) the whole API suite passes with the five flags and no Node; (c) data migration tool (`godlyctl migrate`, ADR-007); (d) the shell runs `godlyd` only (`GHP_STACK=rust` becomes the default, the Node sidecar leaves the package); (e) delete the proxy, `src/server`, `electron/` and the Node-only tests, in one final commit that is easy to revert; (f) security and performance pass; (g) docs and changelog.
5. **Self-update** moves to the daemon: download, verify (`gp-update::manifest`), unpack with zip-level checks (the part left in Node by S8), then `apply-update` to the shell over the same stdio channel (the daemon is the shell's child under `GHP_STACK=rust`).
6. **Not in code here:** the two-week beta, and the real-machine sign-offs; they are listed in the stage note and the mass checklist.

## Consequences
- The Node app stays runnable (all flags off) until step (e). Falling back before then = unset `GP_PANEL_OWNER` and restart both processes.
- `GET /api/platform`, appearance and other small routes move too: nothing is left to Node.
