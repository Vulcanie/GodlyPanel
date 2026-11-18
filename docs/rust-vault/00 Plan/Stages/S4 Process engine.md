---
tags: [stage, rust]
stage: S4
size: XL
depends: [S2, S3]
status: done-in-code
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
| 2 `gp-platform` | Plain functions with Windows and Linux bodies chosen by `cfg` (no trait needed: the target is fixed at build time); sysinfo for process facts | Done: 11 tests on Windows, Linux compile-checked, no `unsafe` anywhere |
| 3 `gp-protocols` | RCON x2, telnet, A2S, Minecraft status, Palworld REST; fake-server tests | Done: 49 tests |
| 4 `gp-process` core | Registry, op locks, start/stop with the fake game, console capture | Done: engine (start, RCON/telnet/process stop, ownership by folder), op locks, pid/intent/log stores, `fakegame` binary; 9 lifecycle tests + 44 unit tests. Non-windowless modes left to wave 5 |
| 5 `gp-process` supervision | Crash policy, auto-restart, polling, stats, adoption, window modes | Done: crash policy, supervisor, adoption, waits and broadcast, status poller, window modes; 120 unit + 15 lifecycle + 5 supervisor tests. Node-side handover test needs wave 6 |
| 6 routes and cutover | Routes, SSE hub, `processClient.js`, `GP_PROCESS_OWNER` flag, `GP_TARGET=rust` suite | 6a, 6b and 6c written (see Progress); the machine-time items in the exit criteria are the user's |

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

Waves 2 and 3 done. `gp-platform` is safe Rust only: `sysinfo` for processes, `netstat` (Windows) or `/proc` (Linux) for port owners, `taskkill` or `kill` for stopping, `CommandExt::creation_flags`/`process_group` for detaching. A direct spawn with `CREATE_NO_WINDOW` replaces Node's hidden-`cmd` wrapper, so there is no child pid to hunt for. `gp-protocols` follows gamedig 5.3.3 for A2S, Minecraft status and Palworld REST (skipped: bzip2 split replies, Bedrock, GS4/RakNet fallbacks, the separate ping packet). Source RCON matches `rcon-client` exactly: the first packet with the command's id is the reply, no end marker.

Wave 4 done. `gp-process` has `Engine` (control.rs) over `ServerStore`, `PidRegistry`, `IntentStore` and `Ops`. Stop follows Node: RCON (save, settle, stop sent without waiting for a reply, since a stopping server drops the socket), falling back to closing the process when RCON fails and the entry names one; otherwise graceful close then force after the profile grace, only ever on processes running from the server's own folder (others get a 409). Lifecycle tests run a copy of the Rust `fakegame` per server folder. Window modes and script launch came in wave 5.

Wave 5 done. `crash.rs` is the pure crash policy (only judges a server it has seen online or restarted this session), `supervisor.rs` applies it (auto-restart, hung restart, give-up, autostart, activity events), `adopt.rs` takes over running servers (recorded pid, then scan under the server's folders, then port), `lifecycle.rs` has stop/start-and-wait and broadcast, `poll.rs`/`state.rs` the status poller. Window modes: `effective_window_mode` ports the Node rules; windowless is a direct spawn, hidden and minimised go through the bundled PowerShell launchers (`GHP_RESOURCE_ROOT/scripts`), with no pid recorded (found later by folder). Hiding the console window afterwards stays in Node's `serverWindows.js`, called from `processClient.js` in wave 6. Known gaps: status fields for session name, password, join address and tags; GS4/Bedrock query fallbacks.


Wave 6 done in code. **6a** `gp-api`: `ProcessHost` (engine, poller, supervisor, SSE `Hub`, job leases, activity feed), the keyed loopback internal API on `GP_INTERNAL_PORT` (default 8767) and `GET /api/events` on the public router. **6b** Node: `services/processClient.js` is the only code that speaks the internal API. With `GP_PROCESS_OWNER=rust`, `serverControl` start, stop and RCON call it (and hide windows after a start the daemon reports as hidden); `serverOps` jobs take a lease on the daemon lock, renewed every 15 s; `pollingService` mirrors the daemon snapshot every 2 s and keeps the fields only Node knows (join address, password, tags) from a seed; `crashWatcher`, auto-start and the Node poller go quiet; `sseHub` forwards each event with an audience (all, admin, nonAdmin, or a permission on a server) and forwards stream drops; activity the daemon writes is pumped to Node listeners (notifier, Discord). With the flag off nothing changes (2454 unit and API tests pass). **6c** The `GP_TARGET=rust` suite runs with `GP_PROCESS_OWNER=rust`; `tests/api/handover.test.js` restarts the daemon with a game running and with its pid record lost; `scripts/soak-process.mjs` is the 24 h harness; the fallback is [[Runbook GP_PROCESS_OWNER]].

**Results (wave 6c).** Flag off: 2460 Node tests pass, 0 fail. `GP_TARGET=rust GP_PROCESS_OWNER=rust`: lifecycle, recovery, console, destination-alert and handover tests pass (handover finds the game by process listing, since a script launch records no pid, and checks the same process after a `godlyd` restart, with and without the pid record). `selfUpdate`, `signedUpdates` and `creationJobs` fail under `GP_TARGET=rust` whatever the owner (S3 harness limits: no IPC channel to the panel, the panel's own port), so they are not S4 regressions. A 4 min, 5-server soak run passes (no errors, worst gap 37 s after a crash, then recovered). Note for the soak: a stop answers when it is under way and the old process needs a few seconds to go, so a start straight after gets 409 busy, then "already running"; the harness waits that out.

**Left for your machine** (cannot be run from here): the 24 h soak on Windows and Linux, the real-game smoke for the 5-game sample on both OSes, and one exercise of the fallback runbook.
