---
tags: [runbook, rust, s5]
---
# Runbook: who writes `servers.json` (`GP_CONTENT_OWNER`)

Decided in [[ADR-013 Content ownership and servers.json]]; the same pattern as [[Runbook GP_PROCESS_OWNER]] ([[ADR-012 Process ownership and handover]]). Until S9 both owners exist; **node** is the default and the fallback.

Filed next to the S4 runbook under `02 Architecture`: there is no `04 Runbooks` folder in the vault.

## What the flag does
| | `node` (default) | `rust` |
|---|---|---|
| Who writes `servers.json` | Node (`data/serverStore.js`) | `godlyd` (`gp_install::servers_store`, the only writer) |
| Add, bulk add, update, remove | Node writes the file | Node calls `services/contentClient.js`, which calls `godlyd` on `/internal/servers` |
| Reads (`all`, `get`, `has`) | Node's memory | Node's memory, re-read from the file when its size or mtime moves (checked at most every 250 ms) |
| Change listeners (`onChange`) | Fired by Node's own writes | Fired by Node's own writes, and with `{type: "reload"}` when the file changed under it |
| `servers.json` shape, `.bak` | Node's | Identical (tab-indented, trailing newline, `.bak` of the version before) |
| Internal routes on the loopback port | Not mounted (404) | `/internal/servers`, `/internal/servers/{name}`, `/internal/servers/bulk`, behind `x-gp-proxy-key` |

Set `GP_CONTENT_OWNER=rust` for **both** processes: the daemon and the Node app. `GP_CONTENT_OWNER=rust` **requires** `GP_PROCESS_OWNER=rust`: the mod and update routes take their locks and stops from the daemon's process engine, and `godlyd` refuses to start with content on and processes off. (Process owner alone is fine.) The internal port (`GP_INTERNAL_PORT`, default 8767, loopback only) must be the same for both.

## Turning it on
1. Stop nothing. Servers keep running; the file is not touched by the switch.
2. Start `godlyd` with `GP_CONTENT_OWNER=rust`. It opens `servers.json` in the data folder: creates it when missing, and if it is damaged, takes the last good copy from `servers.json.bak` and writes it back. A damaged file with no usable `.bak` stops the daemon with an error; it is never overwritten with an empty list.
3. Restart the Node app with `GP_CONTENT_OWNER=rust` and the same `GP_INTERNAL_PORT`.
4. Check (below).

## Checks that it is healthy
- The daemon log has `the content owner is on (GP_CONTENT_OWNER=rust): godlyd writes servers.json`.
- `GET http://127.0.0.1:8767/internal/servers` with the header `x-gp-proxy-key: <proxyKey>` answers `{"servers": [...]}` in file order. The proxy key is in `secrets.json` (in `GHP_SECRETS_DIR`, or the data folder). A 404 means the content owner is off, or the key is wrong: the routes answer the same way to both, on purpose.
- Add a server from the panel: it appears at once, and `servers.json` has it. `servers.json.bak` holds the version from before.
- If the daemon is not running, adding or changing a server fails with a 503 (`The process engine (godlyd) is not answering`) and the file is unchanged. Nothing is written by Node in that state.

## Falling back to Node
Use when `godlyd` crashes repeatedly, a write is refused for no reason you can see, or the daemon cannot be started.
1. Remove `GP_CONTENT_OWNER` (or set it to `node`) for the Node app and restart it. Node now reads `servers.json` and writes it itself. **Do this first**: while the flag is on in Node, Node sends every change to the daemon.
2. Stop `godlyd`, or restart it without the flag. With the flag off it writes nothing, and it does not open `servers.json`.
3. `servers.json` stays valid throughout: Rust writes the same shape, with the same key order and tab layout, so Node reads it as it always did. Nothing is lost: each write leaves the previous version in `servers.json.bak`.
4. A change the daemon made in the same moment as the switch is in the file, so Node sees it at its next read.

Never leave Node on `node` while the daemon is on `rust` and still answering Node calls: Node would write the file while the daemon writes it too. Switching Node off first, as above, avoids that.

## What else the daemon answers with the flag on (wave 9)
Answered by Rust: the file manager (list, read, write, mkdir, rename, upload, unzip, download, trash; uploads and downloads stream), pack-game creation (`POST /api/servers` when the form carries every port; job ids start with `rs_`, plus a new `POST /api/servers/create/{jobId}/cancel`), the update action and its loopback twin, the auto-update toggle and the auto-update loop (Node's timer is a no-op), mods and modpack routes for the seven mod games (install, lock, updates, upload, enabled, remove), and the bundle upload.
Forwarded to Node through the proxy (same answers as before; Node writes through `contentClient`): JS-template games and pack games sent without ports, templates, config, ports, options, history, update rollback, batch-files, bundle export/import and their job polls, client-pack, share, ARK script-id mods. Bundle import stays on Node until S6 because it writes options and schedules, which Node still owns.
Fallback: the three steps above, plus nothing else. The update log, history, mod locks and the settings files are the Node formats.

## Known gaps (accepted for S5)
- Pre-SteamCMD update messages (stop failures, restart notes) are not in the update log; Node writes the log only when SteamCMD starts and so does Rust now.
- The auto-update loop keeps its build-time health timeout; manual updates read the setting per update.
- The pre-update backup and its restore call Node's backup service over loopback (ADR-013 item 4) until S6.
- Events: with `GP_PROCESS_OWNER=rust` the daemon also puts `{type: "servers.changed", change}` on the activity feed that Node pumps. Node ignores that type for its activity listeners. Without the process flag there is no feed route, so Node learns of daemon writes from its own file check alone, within 250 ms.
- Node's reads stay on memory for up to 250 ms after a daemon write it did not ask for; a write it asked for is visible when the call returns.
- A server named `bulk` is reachable under the name routes as well (`/internal/servers/bulk` answers GET, PATCH and DELETE for it).
- `POST /internal/servers/bulk` skips names already taken, as Node's `addMany` does; a bad entry (not an object, or no name) refuses the whole batch with 400 and writes nothing.
