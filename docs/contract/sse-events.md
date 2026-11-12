# Server-Sent Events contract

The live-update streams the panel serves, and every event they carry. The Rust server must reproduce these byte for byte where a client depends on them. Everything here was read from code in `src/server` and `ui/src`; line numbers are the ones at the time of writing. Items that were not verified are listed in section 5.

Scope: two endpoints, both `GET /api/events`, both built by one function (`addSseClient`, `src/server/services/sseHub.js:52`).

## 1. Endpoints

### 1.1 Panel: `GET /api/events`

- **Mounted by:** `src/server/routes/dashboard.js:16-18` (`router.get("/events", ...)`), mounted at `/api` with `requireViewer` in `src/server/routes/panelRoutes.js:40` (`router.use("/api", viewers, dashboardRoutes)`), and the panel router is mounted at the root in `src/server/app.js:113-114`.
- **Listener:** the panel's own port (`index.js:142`, bound to `127.0.0.1` or `0.0.0.0` per `config.http.bindAll`). Every request first passes `createLanOnly` (`app.js:88`), which refuses any request carrying `cf-connecting-ip` or `cf-ray` (`src/server/middleware/lanOnly.js:108-119`) and any peer outside the LAN.
- **Auth:** the `gp_session` cookie, resolved by `attachUser` (`src/server/middleware/auth.js:92-134`). The role is re-read from the store and the token's `sv` must match the user's `sessionVersion`. `requireViewer` (`auth.js:152-156`) then needs any known role. A missing or bad session gets a normal JSON 401 `{"error":"Sign in required.","code":"unauthenticated"}` before any stream starts. A role that no longer exists gets 403.
- **Who may open it:** any known role, including `guest`, `moderator` and `admin`. What each receives is decided per event (section 2).
- **Request:** no query parameters, no body. The client opens it with `new EventSource("/api/events")` (`ui/src/hooks/usePanelData.js:54`), so the browser sends the cookie automatically (same origin).

### 1.2 Community listener: `GET /api/events`

- **Handler:** `src/server/services/communityListener.js:228`, `app.get("/api/events", requireViewer, (req, res) => addSseClient(req, res, req.user, { ...SSE_GROUP, address: req.communityClientIp }))`.
- **Listener:** the separate community web server, which listens on 127.0.0.1 only and is reached through a Cloudflare tunnel (`communityListener.js:25-27`). Only the chosen public host name is accepted (`communityListener.js:88-93`, otherwise 421).
- **Order matters:** this route is registered before the staff pass-through (`communityListener.js:240`) and before the guest read-only table (`communityListener.js:246-254`), so it is the handler for both guests and staff at this address.
- **Auth:** `attachUser`, then the staff filter at `communityListener.js:118-121` (a staff session is ignored unless staff sign-in is on), then `requireViewer`. Guests and, when enabled, administrators and moderators can open it.
- **Limits:** `SSE_GROUP = { group: "community", maxGroup: 24, perAddress: 2 }` (`communityListener.js:49`). `address` is `req.communityClientIp` (from `cf-connecting-ip` when it is a valid IP, else the socket address; `communityListener.js:97-101`).
- **Filtering:** the same per-event filters as the panel, applied to the stream's `role`, `servers`, `serverRoles` (section 2).
- **Staff sign-in turned off:** `communityView.js:138-141` closes every community stream whose role is not `guest` (`dropClientsWhere`).

### 1.3 Shared behavior (both endpoints)

Both go through `addSseClient` (`src/server/services/sseHub.js:52-90`).

| Aspect | Value | Source |
| --- | --- | --- |
| Status line | Express default (200), not set explicitly | `sseHub.js:52` |
| `Content-Type` | `text/event-stream` | `sseHub.js:53` |
| `Cache-Control` | `no-cache` | `sseHub.js:54` |
| `Connection` | `keep-alive` | `sseHub.js:55` |
| `X-Accel-Buffering` | `no` | `sseHub.js:56` |
| Headers flushed | yes, via `res.flushHeaders()` when available | `sseHub.js:57` |
| Frame format | every frame is `data: <JSON>\n\n`. No `event:`, `id:` or `retry:` lines anywhere in `src/server` (grep verified). All events arrive as the default `message` event | `sseHub.js:20`, `61`, `79`, `87` |
| Retry hint | none sent. The browser's own reconnect delay applies | section 5 |
| Last-Event-ID | not read, not emitted (no `id:` field). No replay | grep: no `Last-Event-ID` in `src/` |
| Hello | first frame, `{"type":"connected","timestamp":<ms epoch number>}` | `sseHub.js:87` |
| Snapshot on connect | none. The hello carries no state. Current state comes from the REST reads the client makes at mount (`usePanelData.js:27-52`) | `sseHub.js:87` |
| Heartbeat | every 15000 ms (`HEARTBEAT_MS`), a frame `data: {}\n\n` (an untyped object, no `type`) | `sseHub.js:9`, `77-83` |
| Buffer cap | a stream whose `res.writableLength` exceeds 1 MiB (1048576 bytes) is dropped | `sseHub.js:13`, `24-27` |

Connection lifecycle, in order:

1. Headers are set and flushed (`sseHub.js:53-57`).
2. The per-group cap is checked (`sseHub.js:59-64`). If full, the stream gets one error frame and is ended. It is never added to the set and gets no heartbeat.
3. Otherwise a client record is made with its heartbeat timer (`sseHub.js:66-84`), added to the set (`sseHub.js:86`), and the `connected` frame is written (`sseHub.js:87`).
4. `req.on("close", () => drop(client))` (`sseHub.js:89`).

## 2. Event catalogue

Every event is one JSON object in one `data:` frame. Types are the `type` key. "All streams" means no filter is passed to `broadcastSseEvent`, so every open stream receives it: panel viewers of every role, and community listener streams (guests, and staff when enabled).

`broadcastSseEvent(payload, filter)` (`sseHub.js:19-36`) writes the same string to each client for which `filter(client)` is truthy, in set-insertion order. The `client` argument has `{ userId, sid, role, servers, serverRoles, group, address }` (`sseHub.js:66-75`).

| Event | Payload shape (JSON keys) | Published by (src path:line) | When | Which clients receive it |
| --- | --- | --- | --- | --- |
| `connected` | `type`, `timestamp` (number, `Date.now()` ms) | `src/server/services/sseHub.js:87` | Once per accepted stream, first frame | The new stream only |
| `error` | `type` ("error"), `message` ("Too many live connections.") | `src/server/services/sseHub.js:61` | A new stream exceeds `maxGroup` or `perAddress`; the stream is then ended | The rejected stream only |
| heartbeat (untyped) | `{}` (the whole frame is `data: {}`) | `src/server/services/sseHub.js:79` | Every 15000 ms on each open stream | Each open stream. Has no `type`, so no listener handles it |
| `server_update` | `type`, `serverName`, `status` (see below) | `src/server/services/pollingService.js:101-114` (`broadcastServerUpdate`), called from `:128` (first sighting) and `:149` (changed), via `diffAndBroadcast` from `:399` in `pollServers` | Each server poll cycle (`polling.serversMs`, default 7500 ms, `src/server/config/configSchema.js:51`), only for servers that are new to the snapshot or whose `online`, `playerCount`, `sessionName`, `joinAddress`, `session` or `playerList` changed (`pollingService.js:134-140`) | Two writes per server. Admin streams (`client.role === "admin"`, `pollingService.js:104`) get the full `status`. Every other stream (`role !== "admin"`, `:112`) gets `status` sanitized by `sanitizeServerStatus(status, "guest")` (`src/server/data/sanitize.js:21-28`), keeping only `GUEST_FIELDS` (`sanitize.js:7-19`: type, online, playerCount, playerList, maxplayers, ping, sessionName, joinAddress, session, port, tags). No per-server (`servers`) filter |
| `server_removed` | `type`, `serverName` | `src/server/services/serverRemoval.js:173`, after the server is removed from the store and state (`:171-172`) | When a server is removed from the panel | All streams (no filter) |
| `server_operation` | `type`, `serverName`, `operation` (the current operation string, or `null`) | `src/server/services/serverOps.js:23` (`announce`, `:22-24`), called at `:50` (lock taken), `:55` (lock released), `:87` (label changed by `setOperationLabel`), `:99` (detached lock taken), `:119` (detached lock released) | Each time a server's operation lock is taken, released or relabelled | All streams (no filter). Payload carries no `since` (that is only in `/api/operations`) |
| `system_stats` | `type`, `stats` (object from `getSystemStats()`, shape not read) | `src/server/index.js:83` (via `publish`, `:76-79`, timer `:81-85`); `src/server/index.js:155` (once at start-up, in the `listen` callback, `:142-156`) | Every `polling.systemStatsMs` (default 10000, `configSchema.js:52`), and once at start-up. No change check | All streams |
| `server_stats` | `type`, `stats` (array from `getServerResourceStats()`, shape not read) | `src/server/index.js:93` (timer `:86-98`) | Every `polling.serverStatsMs` (default 15000, `configSchema.js:53`), only when `polling.enableServerStats` is on (`index.js:97`) and `clientCount() > 0 \|\| discordEnabled()` (`index.js:92`). Note `clientCount()` counts community streams too | All streams |
| `appearance_updated` | `type`, `gameType` (string), `appearance` = `{ mode, color, color2, appId, image, version }` where `image` is `null` or `{ width, height, bytes }` and `version` is the entry's `updatedAt` or 0 (`src/server/routes/appearance.js:33-46`) | `src/server/routes/appearance.js:49` (`announce`, `:48-50`), called at `:105`, `:144`, `:161`, `:175` (admin saves or clears a card's look) | After each admin change to a game type's look | All streams |
| `activity` | `type` ("activity"), `event` = `{ t, type, server, level, message, data? }` (`src/server/services/activityLog.js:26-27`) | `src/server/services/activityLog.js:41` (in `logActivity`, `:26-50`) | Every call to `logActivity`, after the append attempt (the broadcast runs even if the file write failed, `:28-38`). `event.type` is whatever the caller passes (see section 2.1) | Streams where `can(client, "activity.view", event.server)` holds and, if `event.server` is set, `canAccessServer(client, event.server)` holds (`activityLog.js:56-59`). Fails closed. Guests without `activity.view` receive nothing |
| `backup_progress` | `type`, `serverName`, `phase` (string), `detail` (null or caller-supplied) | `src/server/services/backupService.js:246` (`progress`, `:245-247`), called at lines 570, 585, 624, 630, 650, 678, 711, 719, 762, 811, 821, 831, 898, 904 | Each phase change of a backup or restore. Phase values seen: `checking`, `stopping`, `saving`, `copying`, `verifying`, `starting`, `safety-backup`, `restoring`, `done` | Streams where `can(client, "server.backup", serverName)` and `canAccessServer(client, serverName)` hold (`backupService.js:241-243`). Fails closed |
| `clone_progress` | `type`, `jobId`, plus every job field: `id`, `status`, `name`, `from`, `bytes`, `ports`, `error`, `finishedAt`, and `warnings` once set (`src/server/services/cloneService.js:143`) | `src/server/services/cloneService.js:35` (`progress`, `:33-35`), called at `:145` (job created), `:157` (status `configuring`), `:197` (`done`), `:203` (`failed`) | Each clone job state change. `status` values seen: `copying`, `configuring`, `done`, `failed` | Admin streams only (`c.role === "admin"`, `cloneService.js:35`) |
| `export_progress` | `type`, `jobId`, then `publicJob` keys: `id`, `server`, `include`, `secrets`, `status`, `name`, `bytes`, `error`, `createdAt`, `finishedAt` (`src/server/services/exportJobs.js:28-39`), plus `phase` when given | `src/server/services/exportJobs.js:42` (`announce`), called at `:111` (`phase` from `onProgress`) and `:140` | Export job start, phase change and end | Admin streams only (`exportJobs.js:42`) |
| `import_progress` | `type`, `jobId`, then `publicJob` keys: `id`, `status`, `phase`, `name`, `game`, `server`, `installing`, `warnings`, `error`, `code`, `createdAt`, `finishedAt` (`src/server/services/importJobs.js:25-38`) | `src/server/services/importJobs.js:41` (`announce`), called at `:68`, `:89`, `:126` | Import job start, progress and end | Admin streams only (`importJobs.js:41`) |
| `panel_update_progress` | One of four shapes, see below | `src/server/services/panelUpdate.js:229` (`received`), `:234` (`done`), `:237` (`failed`); `src/server/services/selfUpdate.js:105` (`install`) | Download progress, download finished, download failed, and install phase changes | Admin streams only (all four call sites filter on `c.role === "admin"`) |

`panel_update_progress` shapes:

- `{ "type": "panel_update_progress", "received": <bytes>, "total": <asset size> }`. Sent only when `received` has moved more than 2 MiB (2097152 bytes) past the last value sent (`panelUpdate.js:219-230`).
- `{ "type": "panel_update_progress", "done": true }` (`panelUpdate.js:234`).
- `{ "type": "panel_update_progress", "failed": "<error message>" }` (`panelUpdate.js:237`).
- `{ "type": "panel_update_progress", "install": { "phase": "<phase>" } }` (`selfUpdate.js:105`, from `setInstall`).

### 2.1 `activity` event types

`event.type` is dynamic. It is whatever string a caller passes to `logActivity`. There are 86 `logActivity(` call sites in 30 files (grep count). The single-line literal types found by grep are these families (not exhaustive, since some calls span lines):

- `server.*`: `server.recovered`, `server.restarted.auto`, `server.restart_failed`, `server.autostarted`, `server.start_failed`, `server.restarted.scheduled`, `server.imported`, `server.import_install_failed`, `server.cloned`, `server.clone_failed`, `server.export_failed`, `server.bundle_import_failed`
- `backup.*`: `backup.recompress_done`, `backup.copy_failed`, `backup.copied`, `backup.destination_recovered`, `backup.fetched`, `backup.deleted`, `backup.recompressed`, `backup.trimmed`, `backup.over_budget`, `backup.skipped`, `backup.failed`, `backup.restore_failed`, `backup.restart_failed`
- `files.*`: `files.saved`, `files.created`, `files.renamed`, `files.uploaded`, `files.extracted`, `files.deleted`, `files.restored`, `files.purged`
- `mods.*`: `mods.share`, `mods.installed`, `mods.removed`
- `role.*`, `users.joined`, `auth.signed_out`, `community.staff-signin`, `community.staff-on`, `community.staff-off` (`communityView.js:142`)
- `panel.*`: `panel.update_failed`, `panel.updating`, `panel.updated`
- `update.*`: `update.failed`, `update.verified`, `update.backup_failed`, `update.backup_skipped`, `update.rolled_back`
- `schedule.skipped`, `discord.command`, `firewall.rule_added`, `motd.changed`, `preset.saved`, `preset.applied`

Each `event` is also what `/api/activity` returns (`activityLog.js:91-108`), so the shape is shared with the REST read.

## 3. Ordering, coalescing and throttling

- **Ordering within a stream.** Each frame is written synchronously inside `broadcastSseEvent`'s loop (`sseHub.js:21-35`). Frames on one stream are therefore in the order the publishers called `broadcastSseEvent`. There are no sequence numbers and no global ordering guarantee across publishers. Publishers run concurrently on the event loop, so their relative order is the order of their calls.
- **Snapshot of recipients.** The loop iterates `[...clients]`, a copy. A client dropped during the loop is not revisited, and a client added during the loop is not sent that event (`sseHub.js:21`).
- **Two writes for one `server_update`.** Admin and non-admin get separately sanitized copies. Each is its own `broadcastSseEvent` call (`pollingService.js:102-113`).
- **Diff, not timer, for `server_update`.** Nothing is sent when nothing changed (`pollingService.js:134-150`). A server seen for the first time is always sent (`:127-129`). A new subscriber gets no `server_update` for unchanged servers. It relies on the REST read at mount.
- **Poll overlap guard.** `pollServers` refuses to start while a cycle is in flight (`pollingService.js:385-392`). A skipped tick logs a warning and does not queue.
- **Periodic pushes without diffing.** `system_stats` and `server_stats` are sent on their timers whether or not the values changed (`index.js:81-98`). `server_stats` is also skipped when nobody is connected (`index.js:92`).
- **Progress throttling.** Only `panel_update_progress` with `received` is throttled (2 MiB steps, `panelUpdate.js:227`). `backup_progress`, `clone_progress`, `export_progress`, `import_progress` and `activity` are sent on every change, with no coalescing (`backupService.js:245-247`, `cloneService.js:33-35`, `exportJobs.js:42`, `importJobs.js:41`, `activityLog.js:41`).
- **Backpressure.** If a stream's unsent buffer is over 1 MiB, the stream is dropped with `res.end()` (`sseHub.js:24-27`, `38-46`). The server does not queue further events for it. Any `res.write` throw also drops the stream (`sseHub.js:28-34`).
- **Heartbeat.** One `data: {}` per 15 s per open stream (`sseHub.js:77-83`). Its timer is cleared on drop (`sseHub.js:39`).
- **Client fallback.** The client polls REST `/api/status`, `/api/system-stats`, `/api/server-stats` when no message has arrived for 45 s, or when the stream has errored. It checks every 10 s and throttles itself to one poll per 8 s (`ui/src/hooks/usePanelData.js:59-77`).

## 4. Connection limits and cleanup

### 4.1 Limits

- **Panel** (`group = null`): at most `MAX_CLIENTS = 32` streams with `group === null` (`sseHub.js:8`, `59-60`). No per-address limit (`perAddress` defaults to `Infinity`, `sseHub.js:52`).
- **Community** (`group = "community"`): at most 24 (`maxGroup`) and 2 per `address` (`perAddress`) (`communityListener.js:49`).
- The check compares only against streams in the same group, so the panel and community groups do not count each other (`sseHub.js:59`).
- Refused streams get the `error` frame and are ended (`sseHub.js:60-63`).

### 4.2 Cleanup

Each stream is removed by `drop(client)` (`sseHub.js:38-46`): clear the heartbeat, delete from the set, `res.end()`. `drop` is reached by:

- The client closing the connection: `req.on("close")` (`sseHub.js:89`).
- A write failure in `broadcastSseEvent` or the heartbeat (`sseHub.js:29-34`, `79-81`).
- The buffer cap (`sseHub.js:24-27`).
- Server-side ends, all via `dropSessionsFor`, `dropStreamsForSession` or `dropClientsWhere` (`sseHub.js:93-111`):
  - `dropSessionsFor(userId)` on user changes: role (`src/server/routes/users.js:65`), servers (`:75`), server roles (`:87`), disabled (`:97`), password (`:107`), delete (`:120`).
  - `dropStreamsForSession(sid)` when a sign-in ends: a replaced sign-in beyond the 20-per-user cap (`src/server/services/sessionStore.js:16`, `62-67`), a revoked session (`:115-120`), a user's other sign-ins on password change (`:123-132`, called from `communityListener.js:209`), and stale sessions found while listing (`:96-110`).
  - `dropClientsWhere` when staff sign-in is turned off at the community address (`src/server/services/communityView.js:138-141`).
- Stream auth is checked only at open. An already-open stream continues until one of the above drops it. A session that is revoked by any other path (not listed above) stays open.

## 5. Quirks and Unverified list

### 5.1 Quirks the Rust server should keep, or decide on deliberately

1. **`server_added` is handled by the client but never published.** `ui/src/hooks/usePanelData.js:99` handles it with `server_update`. grep finds no publisher in `src/server`. Keep the client case; the server need not emit it.
2. **`appearance_updated` key mismatch.** The server sends `appearance.version` (`appearance.js:44`). The client reads `data.appearance.updatedAt` (`usePanelData.js:125`), so it always gets 0. Keep the payload as the server sends it. Fixing the client or the server is a separate choice.
3. **Moderators see every server's status.** `server_update` is split by admin/non-admin only (`pollingService.js:104`, `:112`). It has no check against the user's `servers` list, so a moderator limited to some servers still gets sanitized status for all of them. `server_operation`, `server_removed`, `system_stats`, `server_stats` and `appearance_updated` have no filter either. Community guests therefore receive the names of all servers and their operations. Whether this is intended is not documented in code.
4. **The error frame looks like a live message.** When a stream is refused, the client's `onmessage` runs first and sets the connection to "live" (`usePanelData.js:80-86`) before the close. The browser then reconnects (no `retry:` sent), and the `error` frame is not a state update.
5. **Heartbeat is an untyped message.** `data: {}` reaches `onmessage` as a normal message. The client counts it as proof of life (`usePanelData.js:82-86`) and calls `emitLive(undefined, {})`, which has no listeners.
6. **No state replay on reconnect.** The comment at `src/server/services/sseHub.js:10-12` says a reconnecting page "is told the current state again". The code sends only the `connected` hello (`sseHub.js:87`). Recovery is the client's own REST polling on error (`usePanelData.js:134-138`) and in the fallback timer. The comment is out of date.
7. **Events have no `event:` name.** The client only uses `onmessage` (`usePanelData.js:80`). A Rust server that adds `event:` lines would break it.
8. **Two places can serve `/api/events` to a staff session.** At the community address the route at `communityListener.js:228` is found before the staff pass-through at `:240`, so staff there get the stream from the community handler, with the community cap and per-address limit.
9. **`activity` broadcasts even when the file write fails** (`activityLog.js:28-41`). The file error is logged and the event is still streamed.
10. **`server_stats` runs when community viewers are connected**, because `clientCount()` counts every group (`index.js:92`).
11. **Caps are per group.** The panel's `mine` filter is `c.group === group` (`sseHub.js:59`), so the panel's 32 and the community's 24 are counted independently.
12. **Frame order and duplicates.** Admin and non-admin streams get different `server_update` payloads for the same change (section 3). A client must not assume one frame per change.

### 5.2 Unverified

- **Shapes of `system_stats` and `server_stats` payloads.** Built by `getSystemStats()` (`src/server/services/systemStats.js`) and `getServerResourceStats()` (`src/server/services/serverResourceStats.js`). Not read. The shape is dynamic from the publisher's view.
- **`backup_progress` `detail` values.** Passed by each caller of `progress` in `backupService.js`. Not read per call.
- **Full `activity` event list and each `data` shape.** Only single-line `logActivity({ type: ... })` calls were grep'd. Multi-line calls and their `data` objects were not read.
- **Full `server_update` status keys for admin.** `pollOne` sets fields beyond those in the placeholder (`pollingService.js:62-79`). Not read in full. `maxplayers` and `ping` are named in `GUEST_FIELDS` but their setting was not checked.
- **`cloneService` job fields after `:143`.** `warnings` is added at `:197`. Other mutations were not read.
- **Session-route behavior.** `src/server/routes/sessions.js` (the `DELETE /sessions/:id` routes in `src/server/routes/users.js:28-35` and the panel's own `/api/auth/sessions`) was not read. Whether each one calls `revokeSession` or `dropStreamsForSession` was not confirmed.
- **Panel `change-password` route** (`src/server/routes/auth.js`) was not read. Whether it drops other streams is unverified; only the community variant calls `revokeUserSessions` (`communityListener.js:209`).
- **Browser reconnect delay.** No `retry:` is sent. The browser default (commonly about 3 s) applies, but the exact value is browser-defined.
- **Middleware on the stream.** `securityHeaders` and `sameOriginOnly` (`app.js:89-90`) were not read. Whether they alter response headers for this route is unverified. No compression middleware exists in `src/server` (grep verified).
- **Node request timeouts.** `communityListener.js:281-284` states that live streams are not cut by the 300 s `requestTimeout`. Node version defaults were not checked.
- **Timer manager.** `registerTimer` (the module that calls the interval functions in `index.js`) was not read. Whether a timer fires once at start-up, and whether intervals have a floor, are unverified.
- **Test coverage.** `tests/api/sessionStreams.test.js`, `tests/api/communityView.test.js`, `tests/api/removal.test.js`, `tests/api/scopedAccess.test.js` and `tests/real/community-view.mjs` exercise `/api/events`. They were not read, so their assertions are not confirmed here.
- **`pollOne` and `discordEnabled()`** were not read. Whether a Discord-only setting changes the `server_stats` gate beyond `index.js:92` is unverified.
- **Client `emitLive` consumers for `server_operation`, `clone_progress`, `export_progress`, `import_progress`, `backup_progress` and `panel_update_progress`** (`ui/src/OperationsContext.jsx:33`, `AutomationPanel.jsx:477`, `ExportBundleCard.jsx:46`, `ImportBundleCard.jsx:61`, `BackupsPanel.jsx:134`, `PanelUpdateCard.jsx:108`) were located by grep. Their handlers were not read.

## 6. Counts

- Endpoints: **2** (`GET /api/events` on the panel, and `GET /api/events` on the community listener).
- Named event types: **14**: `connected`, `error`, `server_update`, `server_removed`, `server_operation`, `system_stats`, `server_stats`, `appearance_updated`, `activity`, `backup_progress`, `clone_progress`, `export_progress`, `import_progress`, `panel_update_progress`.
- Untyped frame: **1** (heartbeat `data: {}`).
- Client-handled name with no publisher: **1** (`server_added`, quirk 1).
- Dynamic `activity.event.type` values: **86** `logActivity` call sites (section 2.1).
