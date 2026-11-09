---
tags: [stage, rust]
stage: S4
size: XL
depends: [S2, S3]
status: not-started
---
# S4 Process engine

**Goal:** The core of the product — starting, stopping, monitoring game servers — runs in Rust on both OSes, using game packs ([[S1 Game packs as data]]) and the platform layer ([[S2 Platform layer and Linux on Node]]). This stage moves the **whole** process area at once ([[ADR-001 Strangler migration]]).

## Scope
- `gp-games`: pack loader, field validation, port allocation, argv builder, config-file renderer, optional Lua hook.
- `gp-platform`: real implementations (Windows Job Objects + windows-sys; Linux pidfd/process groups/cgroups) — the only crate allowed `unsafe`.
- `gp-process`: server state machine (stopped/starting/running/stopping/crashed), start/stop/restart/kill, crash detection + auto-restart policy, op locks (`serverOps`), console log capture and tail, health checks, resource sampling, port conflict checks.
- `gp-protocols`: RCON (Source + Minecraft), A2S/Minecraft/other queries, player lists; gap list vs `gamedig` ([[ADR-005 Rust stack]]).
- Routes: servers list/status/start/stop/restart/console/command/players/stats and SSE events.
- Adoption of already-running servers on daemon start (find by ports, like `747fcf6`).
- Handling of hung leftover processes on start (like `c93eb1f`).

## Exit criteria
- Server-lifecycle API tests pass against Rust with the fake game on Windows and Linux.
- 24 h soak: 20 fake servers start/stop/crash cycles, no leaked processes or handles.
- Real-game smoke for the 5-game sample on both OSes.
- Node process area disabled behind a flag; fallback toggle documented.

## Risks
Biggest in the project: orphaned processes on cutover (handover of running servers between Node and Rust), Windows quirks, query protocol coverage. [[Risk Register]] R-01, R-06.
