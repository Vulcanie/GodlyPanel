---
tags: [stage, rust]
stage: S4
size: XL
depends: [S2, S3]
status: in-progress
---
# S4 Process engine

**Goal:** Starting, stopping, monitoring and talking to game servers runs in Rust on both OSes, using game packs ([[S1 Game packs as data]]) and the platform layer ([[S2 Platform layer and Linux on Node]]). The **whole** process area moves at once ([[ADR-001 Strangler migration]]); ownership, handover and the SSE hub are decided in [[ADR-012 Process ownership and handover]].

## What exists today (Node)
About 3,200 lines across `serverControl`, `serverLifecycle`, `serverState`, `serverOps`, `serverProcesses`, `processRegistry`/`processCheck`, `windowlessLauncher`, `directLaunch`, `launchCapture`, `serverWindows`, `crashWatcher`/`crashPolicy`, `pollingService`, `gameCommands`/`commandScope`, `playerTracker`, `metricsSampler`, `serverResourceStats`, `rconClient`/`telnetClient`, `portCheck`, `batchLaunch`, `logService`, plus `sseHub`. Two launch paths: pack-driven direct launch, and a legacy start script (`.bat` through hidden PowerShell on Windows). Routes: `control.js`, `serverWindowRoutes.js` and the status, console, players, metrics and logs routes in `operations.js`. No Rust crates exist for any of it yet.

## Scope
- `gp-games`: runtime profiles (`games/runtime/profiles.toml`) and the `Launch` recipe a server entry carries. Pack rendering (fields, argv, config files) is creation-time work and moves in S5; start-time only needs the saved `launch`.
- `gp-platform`: Windows (windows-sys) and Linux (nix) implementations, the only crate allowed `unsafe`: detached spawn, alive-by-pid-and-start-time, process listing, graceful close, kill tree, priority, resource sampling, port probe.
- `gp-protocols`: Source RCON, Minecraft RCON, telnet, A2S and Minecraft status queries, player list parsing; gap list against `gamedig`.
- `gp-process`: pid registry, state machine (stopped/starting/running/stopping/crashed), op locks, start/stop/restart/kill, crash policy and auto-restart, auto-start, console log capture and tail, status polling, resource stats, adoption.
- `gp-api`: process routes, SSE hub, internal API plus `processClient.js` on the Node side.

## Waves
| Wave | Work | Done when |
|---|---|---|
| 0 research (Haiku) | Which query protocol each pack uses; every Node caller of start/stop/status/RCON; SSE event types and payloads; the quirks behind `747fcf6`, `c93eb1f` and other process fixes; the fake-game tool's current behaviour | Notes in `01 Inventory`, gap list reviewed |
| 1 `gp-games` | Runtime profiles as data (replaces the type switches in `gameCommands`, `pollingService`, `rconClient`, `serverControl`) plus `Launch`; Node parity test | Done: profiles.toml, `runtimeProfiles.test.js` (14), Rust crate (8 tests) |
| 2 `gp-platform` | Traits plus Windows and Linux impls, fake child for tests | Unit and OS-gated tests, no `unsafe` outside the crate |
| 3 `gp-protocols` | RCON x2, telnet, A2S, Minecraft status; recorded-packet tests | Round-trip tests against fake servers |
| 4 `gp-process` core | Registry, op locks, start/stop with the fake game, console capture | Lifecycle test file passes in-process |
| 5 `gp-process` supervision | Crash policy, auto-restart, polling, stats, adoption, window modes | Crash-loop and adoption tests, handover test |
| 6 routes and cutover | Routes, SSE hub, `processClient.js`, `GP_PROCESS_OWNER` flag, `GP_TARGET=rust` suite | Exit criteria below |

Waves 1 to 3 are independent and can run as parallel Haiku jobs on separate crates. Wave 4 needs all three.

## Exit criteria
- Server-lifecycle API tests pass against Rust with the fake game on Windows and Linux.
- Handover test: servers started by Node are adopted by `godlyd` after a restart, with none orphaned or started twice, and `godlyd` restarts leave servers running.
- 24 h soak: 20 fake servers through start/stop/crash cycles, no leaked processes or handles.
- Real-game smoke for the 5-game sample on both OSes.
- Node process area disabled behind `GP_PROCESS_OWNER`, with the fallback runbook written and exercised once.

## Risks
Orphaned processes on cutover ([[Risk Register]] R-06), Windows quirks (hidden windows, console groups, Job Objects), and query-protocol coverage against `gamedig`. Also: the internal API is a new security surface (loopback only, keyed), and the 24 h soak and real-game smoke need machine time from the user.

## Decisions made here, for you to veto
- Legacy `.bat` start scripts stay supported (hidden `cmd /c` on Windows, `sh` on Linux).
- Window hide/show comes last and starts as a helper-script call.
- The SSE hub moves to Rust in this stage.
- Query gaps are settled per game after wave 0, not all at once.

## Progress
Plan accepted 2026-11-17 ([[ADR-012 Process ownership and handover]] accepted). Wave 0 (research) done: notes in `01 Inventory` (`S4 query protocols`, `S4 process callers and events`, `S4 process quirks and tests`). Findings: only 7 games use gamedig and 4 use RCON, all defined in `gameTemplates.js` rather than packs; the fake game needs slow-stop, leftover, locked-log and port-binding modes before the soak; ADR-012 supersedes the callers note on locks, intent and SSE.
