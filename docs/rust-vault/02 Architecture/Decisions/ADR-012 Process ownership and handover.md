---
tags: [adr, rust, process]
status: accepted
stage: S4
---
# ADR-012 Process ownership and handover

## Problem
Game servers are meant to outlive the panel. Today Node starts them detached, records `{pid, exe}` in a pid file, and finds them again by image name and install folder (`serverProcesses.js`, `windowlessLauncher.js`). When S4 moves the process area to Rust, three things must keep working: servers already running at cutover must not be orphaned or double-started; the parts of Node that still start and stop servers (scheduler, Discord commands, updates, backups, batch launch) must reach the new owner; and the browser must keep getting live status.

## Decision
1. **One owner, chosen by a flag.** `GP_PROCESS_OWNER=node|rust` (default `node` until the stage exits). When `rust`, `godlyd` owns every process-area route and file; Node must not touch a game process itself.
2. **Node becomes a client.** `serverControl.startServer/stopServer/sendRconCommand`, `isServerRunning` and the crash watcher are replaced, under the flag, by `processClient.js`, which calls `godlyd` on a loopback-only internal API with the proxy key from [[ADR-010 Trusted identity forwarding]]. Callers do not change. This is the only way scheduler, Discord, updates and backups keep working until S5-S7 move them.
3. **Files.** Rust owns the pid file, `serverIntent`, crash and recovery state, and console logs. Server entries (`servers.json`, where each entry carries its own `rconPassword`) stay Node-written until S5 (settings routes); Rust re-reads the file when its size or mtime changes, as it does `users.json`.
4. **Handover rules.** A game process is never in a kill-on-close job and never in the daemon's process group (Windows: `CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS`; Linux: `setsid`), so restarting `godlyd` or Node leaves servers running. On start the daemon adopts: first the recorded `{pid, exe, start time}` (pid reuse is caught by start time), then a scan for the program under the server's roots, then a port check as in `747fcf6`. A leftover hung process on a start is handled as in `c93eb1f`.
5. **Live events.** S4 moves the SSE hub to Rust (ADR-011 deferred it). `godlyd` holds the browser streams and per-session filtering. Node publishes its own events (activity, jobs) through `POST /internal/events` on loopback. This also makes Rust-written audit lines live.
6. **Fallback.** Setting `GP_PROCESS_OWNER=node` returns control to the Node code, which is kept, untouched, until S9. Switching is only done with the daemon stopped or all servers adopted-clean (see wave 6), and is documented as a runbook.

## Alternatives rejected
- **Rust calls Node for process control.** Keeps the old code alive and gains nothing.
- **Move scheduler, Discord and updates in the same stage.** They are S6/S7; bundling them ruins the one-stage-one-risk rule ([[ADR-001 Strangler migration]]).
- **Rust owns the pid file but Node still polls.** Two pollers disagree about status and double-send events.

## Consequences
- New internal API surface to secure: loopback socket and proxy key only, never routed from the public listener.
- Windows window hide/show (`serverWindows.js`, PowerShell) ships last in S4 and is kept as a helper script call at first; a native version is optional.
- Query-protocol gaps against `gamedig` are listed in wave 0 and decided per game, not all at once.
