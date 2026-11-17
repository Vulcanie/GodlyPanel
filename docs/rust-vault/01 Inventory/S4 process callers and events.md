---
tags: [inventory, s4]
---
# S4 process callers and events

Facts from a read-only grep and file reads of `src/server`, `electron/`, `ui/src` and `docs/contract/routes.md`. File:line is the line where the call or definition sits. "unclear" marks anything not confirmed.

Process-owning files (excluded from Part A callers): `services/serverControl.js`, `services/serverState.js`, `services/serverProcesses.js`, `services/windowlessLauncher.js`, `services/serverWindows.js`, `services/serverOps.js` (lock), `services/serverLifecycle.js` (waits), `data/serverIntent.js`.

`electron/` has no references to any of the listed functions (grep returned nothing).

## A. Callers by module

Note: `isServerRunning`, `isFullyStopped`, `isProgramAlive` live in `services/serverState.js` (31, 48, 14), not in `serverControl.js`.

### A1. Routes

| Module | Calls (file:line) | What it needs |
| --- | --- | --- |
| `routes/control.js` | `startServer` 64; `stopServer` 93; `sendRconCommand` 155; `findServerProcesses` 55; `checkProcess` 55; `ownedProgramRunning` 55; `runDetached` 46,70,92,98,104; `currentOperation` 39,85; `cancelOperation` 40,86; `waitUntilIdle` 41,87; `isCancelled` 65; `isServerRunning` 71; `resetRecovery` 63,76; `waitUntilOnline` 65; `waitUntilStopped`/`stopAndWait`/`startAndWait` 78,79,94; `serverStatus` 52; `pollServers` 169; `runDetached` (rollback) 196 | start, stop, restart, RCON, process check, status read, lock (start/stop cancel a "starting" wait first) |
| `routes/operations.js` | `runDetached` 76,104,171 (backup, recompress, restore); `recoveryState` 244,264; `serverStatus` 337; `isServerRunning` 361 (player-admin) | status read, running check, lock |
| `routes/mods.js` | `runOperation` 66; `isFullyStopped` 67 | lock + "fully stopped" check |
| `routes/dashboard.js` | `serverStatus` 21,25; `allOperations` 30 | status read (sanitized by role), operations snapshot |
| `routes/api.js` | `isServerRunning` 152,163,180,188,245,259 | running check (port, removal/delete, and MOTD guards; exact purpose of 245 not confirmed) |
| `routes/serverWindowRoutes.js` | `serverStatus` 129; `hideWindows` 135,149; `showWindows` 131,152; `markHidingStarted` 134,148; `readServerLog` 160; `launchProblem` 38,121; `serverLogPath` 40; `deriveLaunch` 52,110; `captureLaunch` 58 | window control, log read, launch config (launch detection is pure, no process touch except capture) |

### A2. Services

| Module | Calls (file:line) | What it needs |
| --- | --- | --- |
| `services/crashWatcher.js` | `startServer` 129,154; `isProgramAlive` 71 (with `{shared:true}`); `serverStatus` 59,69; `currentOperation` 64,75; `runOperation` 125,150; `getIntent`/`intentSince` 3 (import) | crash detection (process alive), restart, lock, intent read |
| `index.js` (boot) | `checkServersOnce` 119 (every 5 s); `startAutoStartServers` 168 (once, 12 s after boot); `pollServers` 72,152; `clientCount` 92 | scheduler hooks, not process calls themselves |
| `app.js` | `initServerIntent` 30 (import) | intent store init (Node-only) |
| `services/pollingService.js` | `findServerProcesses` 272 (with `listByNameShared`); owns `serverStatus` 41; `syncServerStatusKeys` 52; `pollServerNow` 314 | status producer: needs process enumeration per server |
| `services/serverState.js` | `findServerProcesses` 18,35,51; `ownedProgramRunning` 35; `ownedProgramGone` 51; `getRecordedPid` 37,49; `pollServerNow` 53; `serverStatus` 32 | the helper layer the callers above go through |
| `services/serverLifecycle.js` | `isFullyStopped` 17,20; `pollServerNow` 31; `isProgramAlive` 34; `isServerRunning` 46; `stopServer` 48; `startServer` 57; `sendRconCommand` 71; `broadcast` 66 (RCON `say`) | stop/start wait loops, RCON announce |
| `services/backupService.js` | `isServerRunning` 606,755; `isFullyStopped` 759; `sendRconCommand` 637,639,706 (save-off / save-all / save-on); `startServer` 714,907 | RCON (save pause), start, running check, lock is in routes |
| `services/scheduler.js` | `runOperation` 106,117,133; `isServerRunning` 115,145,155 (default `isRunning` at 88); `sendRconCommand` 156; `broadcast` 149 | lock, running check, RCON |
| `services/updateService.js` | `stopServer` 133; `startServer` 153,243; `serverStatus` 91,96,128,130 | stop/start of update groups, status read |
| `services/updateSafety.js` | `isServerRunning` 119; `serverStatus` 71 | running check |
| `services/autoUpdateService.js` | `sendRconCommand` 34; `serverStatus` 28 | RCON, status read |
| `services/playerAdmin.js` | `isServerRunning` 182,389,405,436; `sendRconCommand` 183 | RCON, running check |
| `services/serverCreationService.js` | `startServer` 690; `stopServer` 694 | start, stop |
| `services/exportJobs.js` | `runOperation` 78 (rejects when lock busy) | lock |
| `services/cloneService.js` | `isFullyStopped` 118 | stopped check |
| `services/motdService.js` | `isFullyStopped` 139 | stopped check |
| `services/presetService.js` | `isFullyStopped` 131 | stopped check |
| `services/serverBundle.js` | `isFullyStopped` 217 | stopped check |
| `services/rconRotation.js` | `isFullyStopped` 172 | stopped check |
| `services/firewallCheck.js` | `findServerProcesses` 157 | process enumeration |
| `services/metricsSampler.js` | `serverStatus` 30 | status read |
| `services/serverPorts.js` | `serverStatus` 303 | status read |
| `services/discordCommands.js` | `serverStatus` 106,113; `currentOperation` 60; `runDetached` 147 ("backing up") | status read, lock, Discord-driven backup (Node keeps this per S4 scope) |
| `services/selfUpdate.js` | `allOperations` 138 | operations snapshot |
| `services/serverRemoval.js` | `forgetPid` 118; `forgetIntent` (import 10); `broadcastSseEvent` 173 | pid cleanup on removal |
| `services/serverWindows.js` | `hideWindows` 168,180 (internal) | window control |
| `services/serverControl.js` (process file, for reference) | exports `startServer` 58, `stopServer` 215, `sendRconCommand` 380, `sendTelnetSave` 26; calls `setIntent` 71,216, `getRecordedPid` 270,310,364, `forgetPid` 181,242,251,264,273, `findServerProcesses` 307,333,338, `hideWindows` 82,181, `launchWindowless` 77, `sendTelnetSave` 262 (only caller) | n/a |
| `services/bundleImport.js` | `forgetIntent` (import 9) | intent cleanup, usage not confirmed here |

### A3. Caller summary by need

| Need | Callers |
| --- | --- |
| Start | control.js, crashWatcher.js, backupService.js (907, 714), updateService.js, serverLifecycle.js, serverCreationService.js |
| Stop | control.js, serverLifecycle.js, updateService.js, serverCreationService.js |
| Status read (`serverStatus`) | dashboard.js, control.js, operations.js, crashWatcher.js, autoUpdateService.js, updateService.js, updateSafety.js, metricsSampler.js, serverPorts.js, discordCommands.js |
| Status write / poll | pollingService.js (producer), serverState.js and serverLifecycle.js (`pollServerNow`) |
| RCON | control.js (`rcon`), backupService.js (save pause), scheduler.js, playerAdmin.js, autoUpdateService.js, serverLifecycle.js (`broadcast`) |
| Process enumeration | pollingService.js, serverState.js, control.js, firewallCheck.js, serverControl.js |
| Running / stopped checks | api.js, operations.js, control.js, backupService.js, scheduler.js, playerAdmin.js, updateSafety.js, mods.js, cloneService.js, motdService.js, presetService.js, serverBundle.js, rconRotation.js |
| Lock (`runOperation` / `runDetached`) | control.js, operations.js, mods.js, crashWatcher.js, scheduler.js, exportJobs.js, discordCommands.js |
| Recovery state | crashWatcher.js (`checkServersOnce`, `resetRecovery`), operations.js (`recoveryState` 244,264), index.js (119,168) |
| Pid / intent | serverControl.js and serverState.js (pid); serverRemoval.js (`forgetPid`); serverIntent set only in serverControl.js (71,216) |
| Window / log | serverWindowRoutes.js, serverWindows.js, serverControl.js (`hideWindows`, `launchWindowless`) |

## B. Live events (SSE)

### B1. Stream and hub

- Hub: `src/server/services/sseHub.js`. One set of clients. `broadcastSseEvent(payload, filter?)` (19) writes `data: <json>` to every client, or only to those where `filter(client)` is true.
- Client record (66-84): `userId`, `sid`, `role`, `servers` (per-server limit list, from `user.servers`), `serverRoles`, `group`, `address`, heartbeat.
- Limits: `MAX_CLIENTS` 32 per group (default `maxGroup`, 52-60); `HEARTBEAT_MS` 15 s; a client whose unsent buffer passes 1 MB is dropped (13, 24).
- Stream sends `{type:"connected", timestamp}` on open (87); heartbeat is `data: {}` (79).
- Drops: `dropSessionsFor(userId)` 93 (users.js:13), `dropStreamsForSession(sid)` 100 (sessionStore.js:6), `dropClientsWhere(test)` 107 (communityView.js:7, sessionStore.js:6).

### B2. Event list

| Event `type` | Payload | Emitted by (file:line) | Who receives |
| --- | --- | --- | --- |
| `connected` | `{timestamp}` | sseHub.js:87 | the new client |
| `error` | `{message:"Too many live connections."}` | sseHub.js:61 | the refused client, then closed |
| (heartbeat) | `{}` | sseHub.js:79 | every client |
| `server_update` | `{serverName, status}` | pollingService.js:102-113 via `diffAndBroadcast` (118-151), called at 399 | admin gets full status; all others get `sanitizeServerStatus(status,"guest")` (sanitize.js:7,21). Filter is by role only. |
| `server_added` | unclear | no emitter found in `src/server`; UI handles it (usePanelData.js:99) | unclear |
| `server_removed` | `{serverName}` | serverRemoval.js:173 | every client (no filter) |
| `server_operation` | `{serverName, operation}` (`operation` null when done) | serverOps.js:23 (`announce`) | every client (no filter) |
| `system_stats` | `{stats}` | index.js:83 (timer), index.js:155 (boot) | every client |
| `server_stats` | `{stats}` | index.js:93, only when `clientCount() > 0` or Discord is enabled | every client |
| `appearance_updated` | `{gameType, appearance}` | routes/appearance.js:49 | every client |
| `activity` | `{event}` | activityLog.js:41 (`logActivity` path) | `activityVisibleTo`: needs `activity.view` for `event.server` and `canAccessServer` (activityLog.js:56-59) |
| `backup_progress` | `{serverName, phase, detail}` | backupService.js:247 | `backupProgressVisibleTo`: `server.backup` and `canAccessServer` (242-244) |
| `clone_progress` | `{jobId, ...job}` | cloneService.js:35 | role `admin` only |
| `export_progress` | `{jobId, ...publicJob, ...extra}` | exportJobs.js:42 | role `admin` only |
| `import_progress` | `{jobId, ...publicJob}` | importJobs.js:41 | role `admin` only |
| `panel_update_progress` | `{received,total}` / `{done:true}` / `{failed}` / `{install:{phase}}` | panelUpdate.js:229,234,237; selfUpdate.js:109 | role `admin` only |

Server-scoped events (`server_update`, `server_operation`, `server_removed`, `system_stats`, `server_stats`, `appearance_updated`) are not filtered by a per-server list. `client.servers` is stored (sseHub.js:72) but no emitter in the grep reads it, so a moderator limited to some servers gets status and operation events for all of them. Unclear whether that is intended.

Other broadcast-named functions (not SSE): `broadcast` in serverLifecycle.js:66 and scheduler.js:149 and discordCommands.js:156 send RCON chat, not SSE.

### B3. SSE HTTP routes

| Method | Path | Mount and permission | Source |
| --- | --- | --- | --- |
| GET | `/api/events` | panel: viewers (any signed-in viewer), via `panelRoutes.js:40` | `routes/dashboard.js:16` |
| GET | `/api/events` | community listener: `requireViewer`, own group and per-address cap | `services/communityListener.js:228` |

No other `text/event-stream` route found in `src/server`.

### B4. UI subscription

- Opens `new EventSource("/api/events")` at `ui/src/hooks/usePanelData.js:54`, only while signed in (dependency list at 145).
- Message switch (80-132): `server_update`/`server_added` set `servers[serverName]`; `server_removed` deletes it; `system_stats`, `server_stats`, `appearance_updated` update their state. Every event is also passed to `emitLive(type, data)` (96).
- Fallback: polls `/api/status`, `/api/system-stats`, `/api/server-stats` every 10 s when the stream is quiet for 45 s or on error (59-77).
- Fan-out: `ui/src/liveEvents.js` (`onLive` / `emitLive`). Subscribers: `ActivityPanel.jsx:160` (activity), `AutomationPanel.jsx:59` (activity), `AutomationPanel.jsx:477` (clone_progress), `BackupsPanel.jsx:134` (backup_progress), `BackupsPanel.jsx:141` (activity), `OperationsContext.jsx:33` (server_operation), `ExportBundleCard.jsx:46`, `ImportBundleCard.jsx:61`, `PanelUpdateCard.jsx:108`, `SchedulesPanel.jsx:105` (activity), `UpdateBanner.jsx:64` (activity).

## C. Process-area routes

Permission names are from `requirePermission(...)` calls. Routes marked "admin group" sit behind `requireRole("admin")` in `routes/panelRoutes.js` (`api` mount at line 52, `serverWindowRoutes` mount at `api.js:57`). Routes marked "operator group" sit behind `requireOperator` (panelRoutes.js:43-44). `docs/contract/routes.md` lists every path below; permission names come from the route files, not the contract doc.

### C1. Control (start, stop, restart, update, RCON)

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| POST | `/api/control/:serverName/:action` (`start`, `restart`, `stop`, `update`, `update-reboot`) | `server.control`; `server.update` for update actions | control.js:125-131, 35-108 |
| POST | `/api/control/:serverName/rcon` (action `rcon`, body `command`) | `server.console`; plus `checkCommand` scope check (control.js:141) | control.js:128,135-160 |
| GET | `/api/control/:serverName/update/status` | `server.update` | control.js:180 |
| POST | `/api/control/:serverName/update/rollback` | `server.update` | control.js:193 |

Notes: `startNow` and `stopNow` are reached only internally; the route returns 400 "Invalid action" for them (control.js:164). Responses return after the command is sent; the lock holds until finished (control.js:31-34).

### C2. Server status and overview

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| GET | `/api/events` | viewer | dashboard.js:16 |
| GET | `/api/status` | viewer (sanitized by role) | dashboard.js:20 |
| GET | `/api/status/latest` | viewer (sanitized by role) | dashboard.js:24 |
| GET | `/api/operations` | viewer | dashboard.js:29 |
| GET | `/api/server/:serverName/overview` | `server.control` | operations.js:525 |
| GET | `/api/server/:serverName/checklist` | `server.control` | operations.js:417 |
| GET | `/api/server/:serverName/network` | `server.control` | operations.js:423 |
| GET | `/api/server/:serverName` (server detail) | admin group | api.js:82 |
| GET | `/api/server/:serverName/options` | `server.control` | operations.js:242 |
| PUT | `/api/server/:serverName/options` | `server.options` | operations.js:247 |

### C3. Metrics

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| GET | `/api/metrics/system` | `metrics.view` | operations.js:459 |
| GET | `/api/server/:serverName/metrics` | `metrics.view` | operations.js:463 |
| GET | `/api/server/:serverName/player-stats` | `server.players` | operations.js:467 |
| GET | `/api/server-stats` | viewer | dashboard.js:38 |
| GET | `/api/system-stats` | viewer | dashboard.js:34 |

### C4. Console and RCON credentials

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| POST | `/api/control/:serverName/rcon` | `server.console` (see C1) | control.js:135 |
| GET | `/api/server/:serverName/rcon-password/rotation` | admin group | api.js:293 |
| POST | `/api/server/:serverName/rcon-password/rotate` | admin group | api.js:302 |

There is no separate console route; console is the `rcon` control action.

### C5. Players

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| GET | `/api/server/:serverName/players` | `server.players` | operations.js:334 |
| GET | `/api/server/:serverName/player-admin` | `server.players` | operations.js:350 |
| POST | `/api/server/:serverName/players/kick` | `players.kick` | operations.js:366 |
| POST | `/api/server/:serverName/players/ban` | `players.ban` | operations.js:374 |
| POST | `/api/server/:serverName/players/unban` | `players.ban` | operations.js:382 |
| POST | `/api/server/:serverName/player-lists/:list` | `players.ban` | operations.js:390 |
| PUT | `/api/server/:serverName/player-lists/admins/:player/level` | `players.ban` | operations.js:399 |
| DELETE | `/api/server/:serverName/player-lists/:list/:player` | `players.ban` | operations.js:407 |

### C6. Logs

| Method | Path | Permission | Source |
| --- | --- | --- | --- |
| GET | `/api/server/:serverName/logs` | `server.logs` | operations.js:306 |
| GET | `/api/server/:serverName/logs/:id` (query `search`, `since`, `lines`) | `server.logs`; non-admins get redacted text | operations.js:313 |
| GET | `/api/server/:serverName/log` (process log, `offset` query) | admin group | serverWindowRoutes.js:158 |

### C7. Window modes and launch settings

All admin group (via `api.js:57`); no named permission.

| Method | Path | Source |
| --- | --- | --- |
| GET | `/api/server/:serverName/window` | serverWindowRoutes.js:44 |
| POST | `/api/server/:serverName/launch/detect` | serverWindowRoutes.js:50 |
| POST | `/api/server/:serverName/launch/capture` | serverWindowRoutes.js:57 |
| PUT | `/api/server/:serverName/launch` | serverWindowRoutes.js:62 |
| PUT | `/api/server/:serverName/window-mode` | serverWindowRoutes.js:99 |
| POST | `/api/server/:serverName/windows/:action(hide\|show)` | serverWindowRoutes.js:145 |

## What processClient.js must expose

Minimal set Node callers need after S4 (Node keeps scheduler, Discord, updates, backups):

1. `startServer(server)`: serverControl.js:58 (callers: control, crashWatcher, backups, updates, lifecycle, creation).
2. `stopServer(server)`: serverControl.js:215.
3. `sendRconCommand(server, command, timeoutMs?)`: serverControl.js:380 (callers: control, backups, scheduler, playerAdmin, autoUpdate, lifecycle).
4. `isServerRunning(server)` and `isFullyStopped(server)`: serverState.js:31, 48 (fresh process check, not just cached status).
5. `isProgramAlive(server, {shared})`: serverState.js:14 (crashWatcher, lifecycle).
6. `findServerProcesses(server, {list})` plus `ownedProgramRunning` and `ownedProgramGone`: serverProcesses.js:94 and helpers (used by status and firewall checks).
7. `pollServerNow(name)` and a status snapshot read: pollingService.js:314 and `serverStatus` (41). Status producer may stay in Node if it only consumes processClient results.
8. Window and log: `hideWindows`, `showWindows`, `launchWindowless`, `readServerLog`, `launchProblem` (serverWindows.js, windowlessLauncher.js).
9. Pid helpers: `getRecordedPid(server)`, `forgetPid(name)` (windowlessLauncher.js:71, 54).

Stays in Node (state, not process): `runOperation`/`runDetached`/`currentOperation`/`waitUntilIdle` (serverOps.js), intent (`setIntent`, `getIntent`, data/serverIntent.js), recovery state (crashWatcher.js), SSE (sseHub.js). Unclear whether the Rust side must enforce the lock itself; the current Node callers all take it before calling start/stop.

## Reconciliation with ADR-012 (reviewer note)
The "stays in Node" paragraph above was written without the ADR and is superseded by [[ADR-012 Process ownership and handover]]:
- **Intent and recovery state** move to Rust (it owns the crash watcher), so `processClient` also needs `getIntent`/`setIntent` and a recovery-state read for the UI.
- **Operation locks** (`serverOps`) move to Rust with start/stop, so a Node caller cannot start a server while Rust is stopping it. Node's `runOperation` becomes a thin call that asks Rust to take the lock; the SSE `server_operation` event is emitted by Rust.
- **SSE hub** moves to Rust; Node publishes its own events (activity, backup_progress, clone/export/import, panel-update) via `POST /internal/events`.
- **Status producer** (`pollingService`) moves to Rust, since two pollers would disagree.

Open question for the owner (from the survey): server-scoped SSE events (`server_operation`, `server_removed`, `server_stats`, `system_stats`) are not filtered by a user's per-server list, so a limited moderator sees every server's status. Decide in wave 6 whether to keep that behaviour (golden parity) or fix it (a deliberate behaviour change, which D-03 says to flag).
