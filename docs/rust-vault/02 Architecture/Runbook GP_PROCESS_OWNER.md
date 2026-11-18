---
tags: [runbook, rust, s4]
---
# Runbook: who owns the process engine (`GP_PROCESS_OWNER`)

Decided in [[ADR-012 Process ownership and handover]]. Until S9 both owners exist; **node** is the default and the fallback.

## What the flag does
| | `node` (default) | `rust` |
|---|---|---|
| Starts, stops, restarts game servers | Node (`serverControl`) | `godlyd` (Node calls its internal API through `processClient.js`) |
| Status polling, crash watching, auto-start | Node timers | `godlyd`; Node mirrors the answers every 2 s |
| Per-server job lock (backup, update, restart) | Node (`serverOps`) | `godlyd` holds it; Node jobs take a lease and renew it every 15 s |
| `GET /api/events` stream | Node | `godlyd` (needs `GP_PROCESS_OWNER=rust` on the daemon too) |
| `server-pids.json`, `server-intent.json`, console logs | Node | `godlyd` (same files, same format) |
| `servers.json` | Node | Node (until S5) |

Set `GP_PROCESS_OWNER=rust` for **both** processes (daemon and Node app). One without the other is a bad state: the daemon answers `/api/events` and polls, Node keeps polling too and starts servers itself.

## Turning it on
1. Stop nothing: running game servers are adopted, not restarted.
2. Start `godlyd` with `GP_PROCESS_OWNER=rust`. Optional: `GP_INTERNAL_PORT` (default 8767, loopback only), `GP_PROFILES` (default `<GP_GAMES_DIR or games>/runtime/profiles.toml`), `GHP_RESOURCE_ROOT` (so the bundled launch scripts are found; Node already sets it), `GP_RUST_STATUS_EVENTS=1` (daemon also publishes `server_update`; leave off, Node does it).
3. Restart the Node app with `GP_PROCESS_OWNER=rust` and the same `GP_INTERNAL_PORT`.
4. Check: `GET /internal/health` (with the `x-gp-proxy-key` header) answers `{"owner":"rust",...}`; the dashboard shows the same servers online; the Node log has no `Lost contact with godlyd`.

## Falling back to Node
Use when `godlyd` crashes repeatedly, a game's status is wrong only under Rust, or a lock never releases.
1. Remove `GP_PROCESS_OWNER` (or set it to `node`) for the Node app and restart it. Game servers keep running.
2. Stop `godlyd`, or restart it without the flag. With the flag off it serves the public routes only and never touches game processes.
3. Node reads the pid file and intent file `godlyd` wrote (same format), so servers it started are still found. Nothing is orphaned because games are never in a kill-on-close job.
4. A server that was stopping when you switched may be half-stopped: look at its status, press Stop again if needed.
5. Leases held at the moment of the switch simply expire (60 s); they do not block Node, which has its own lock again.

## Checks that it is healthy
- `GET /internal/snapshot` lists every server in `statuses` and the running jobs in `ops`.
- A backup or restart from the panel shows `server_operation` in the dashboard and clears when done.
- Kill a game from Task Manager with auto-restart on: the activity feed shows `server.crashed` then `server.restarted.auto`.
- After restarting `godlyd` alone, the servers stay online and none is started twice.

## Known gaps (accepted for S4)
- The GS4 and Bedrock query fallbacks are not ported, so servers that need them may show offline under Rust.
- Window hiding after a restart the daemon does by itself (not one Node asked for) is not applied; Node hides windows only for starts it requests.
- Real-game smoke and the 24 h soak (`scripts/soak-process.mjs`) are run by hand on each OS.
