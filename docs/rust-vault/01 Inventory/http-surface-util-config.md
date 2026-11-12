# HTTP surface, middleware, util, config and data stores (Node.js GodlyPanel)

Scope: src/server/routes/*.js, src/server/middleware/*.js, src/server/util/*.js, src/server/config/*.js, src/server/index.js, and non-game files in src/server/data/ (data/games excluded). Read-only inventory for the Rust rewrite. Facts are from code read during this pass; UNKNOWN where not established.

Note on mounting: index.js does not mount routes or middleware. It calls createApp() from src/server/app.js, which is outside this scope. Mount prefixes below are taken from app.js only where it was read (see the HTTP endpoints section).

## Key findings (from this pass)

- 199 Express route registrations were found by grep (the generated docs/contract/routes.md later found 220: the community listener mounts 21 more itself), and every one is listed below: 195 on the panel's own port (app.js) and 4 on the community listener (routes/communityPack.js). The panel count treats `windows/:action(hide|show)` as one registration.
- Five permission names used in guards are NOT in the permission catalog (data/permissionCatalog.js): `backup.restore`, `backup.delete`, `backup.settings`, `schedules.manage`, `server.options`. `can()` checks a role's permission Set, which can only hold catalog names, so every non-admin role is refused on these routes. In effect they are admin-only. The Rust port must decide whether to keep that or fix the catalog. The table records what the code does today.
- `index.js` mounts no middleware or routes. The mount order comes from `app.js`. That file was read for this inventory even though it sits outside the listed scope, and the order is in the Middleware section.
- The community listener's mount prefix (`/api/pack`) is taken from the pack link that routes/mods.js builds (`/api/pack/${token}/`). The mount call itself lives in communityListener.js, which was not read: UNKNOWN.
- Routes that just hand back a service's result are summarised as "service result (JSON)". The service files are outside this scope, so their exact shapes are UNKNOWN.

## Auth legend

- `none`: no session needed.
- `loopback`: the TCP peer must be 127.0.0.1 or ::1 (middleware/auth.js `loopbackOnly`). No session.
- `user`: signed in, and the role still exists (`requireViewer`). Every signed-in account, including guests.
- `operator`: `user` plus at least one permission, on the account's role or on any server it has a per-server role for (`requireOperator`). A guest with nothing is refused here with 403 `forbidden`.
- `admin`: role is `admin` (`requireRole("admin")`).
- `perm:<name>`: `operator` plus `requirePermission(name)`, which also checks the per-server role and the server limit on `:serverName` routes.
- `token`: a secret in the URL path (community listener only).

Mount behaviour: the panel router's `/api` guards run in this order for any `/api/*` request that has not already been answered. `requireViewer` runs on the dashboard mount (line 40 of routes/panelRoutes.js), then `requireOperator` on the control, operations and files mounts (lines 43-45), then the admin-only mounts. An anonymous request to any `/api/*` path therefore gets 401 before the `/api/*` 404 catch-all. A signed-in guest with no permissions gets 403 on every non-dashboard `/api` path.

## HTTP endpoints

Columns: method | path (full, as the browser sees it) | route file | auth required | request body/query summary | response summary | uses multipart upload? | is SSE/streaming?

| method | path | route file | auth required | request body/query summary | response summary | multipart? | SSE/streaming? |
|---|---|---|---|---|---|---|---|
| GET | /api/setup/status | routes/setup.js | none | none | `{setupRequired: bool}` | no | no |
| GET | /api/setup/folder-defaults | routes/setup.js | loopback; 409 once setup is done | none | inspectFolder("") result (services/folderCheck.js, shape UNKNOWN) | no | no |
| POST | /api/setup/check-folder | routes/setup.js | loopback; 409 once setup is done | body `{path}` | inspectFolder(path) result | no | no |
| POST | /api/setup/admin | routes/setup.js | loopback; 409 once setup is done | body `{username, password, serversRoot?}`. serversRoot is checked first, then the account is created, then `paths.serversRoot` is patched | 200 `{success, user:{username, role}}` and sets the `gp_session` cookie; 400 `{error}` | no | no |
| POST | /api/auth/login | routes/auth.js | none; loginGuard (8 failures per account or 30 per address in 10 min, else 429 with Retry-After) | body `{username, password}` | 200 `{user:{username, role}}` + `gp_session` cookie; 400 missing fields; 409 `setup_required`; 401 bad credentials | no | no |
| GET | /api/auth/join | routes/auth.js | none | none | `{open: bool}` | no | no |
| POST | /api/auth/join | routes/auth.js | none; 409 `setup_required` before setup | body `{code, username, password}` | 200 `{user:{username, role}}` + cookie; JoinError status (429 sets Retry-After 60) | no | no |
| POST | /api/auth/logout | routes/auth.js | none | none | `{success:true}`; ends the session and clears the cookie | no | no |
| GET | /api/auth/preferences | routes/auth.js | user | none | `{prefs}` (per-account preferences) | no | no |
| PUT | /api/auth/preferences | routes/auth.js | user | body: partial prefs. Allowed keys: `checklistDismissed` (bool), `updateBannerDismissed` (null or string up to 64), `language` (null or `^[a-z]{2,3}(-[A-Z]{2})?$`). Any other key is 400 | `{prefs}` | no | no |
| GET | /api/auth/me | routes/auth.js | none (401 JSON with code `setup_required` or `unauthenticated` when signed out) | none | `{user: {id, username, role, servers, serverRoles, permissions[], serverPermissions{}, roleName}}` | no | no |
| POST | /api/auth/change-password | routes/auth.js | user; passwordChangeGuard (per account and address) | body `{currentPassword, newPassword}` | `{success}`; 403 wrong current password; revokes the account's other sessions and issues a new cookie | no | no |
| GET | /api/auth/sessions | routes/sessions.js | user | none | `{sessions:[{id, username, role, current, device, ip, via, createdAt, lastSeen, expiresAt}]}` (the caller's own) | no | no |
| POST | /api/auth/sessions/revoke-others | routes/sessions.js | user | none | `{revoked: n}` | no | no |
| DELETE | /api/auth/sessions/:id | routes/sessions.js | user | path id; must be one of the caller's own sessions | `{success, wasThisOne}`; 404 `not_found` | no | no |
| GET | /api/art/:type | routes/art.js | user | path `:type` (safeTypeKey) | image bytes (PNG or JPEG, `Cache-Control: max-age=604800`) for an uploaded image or cached Steam art; empty 404 when there is none or in colour mode | no | binary file, not SSE |
| GET | /api/appearance/ | routes/appearance.js | user | none | `{types{key: publicView}, modes, recommended}` | no | no |
| GET | /api/appearance/:type/steam-candidates | routes/appearance.js | admin | path `:type` | `{appIds}` | no | no |
| PUT | /api/appearance/:type | routes/appearance.js | admin | body `{mode: auto/color/image, color, color2 (#hex), appId (digits)}` | publicView. Also broadcasts SSE `appearance_updated` to clients | no | side effect only (SSE broadcast) |
| POST | /api/appearance/:type/image | routes/appearance.js | admin | multipart field `image`, 12 MB max, held in memory. Type is sniffed from PNG or JPEG bytes | publicView plus `notes[]`; 400 if not PNG or JPEG | yes | no |
| DELETE | /api/appearance/:type/image | routes/appearance.js | admin | none | publicView (mode back to auto) | no | no |
| POST | /api/appearance/:type/refetch | routes/appearance.js | admin | none | publicView | no | no |
| GET | /api/events | routes/dashboard.js | user | none | SSE stream via `addSseClient` (services/sseHub.js, not read). The client is an EventSource, per the comment in auth.js | no | yes, SSE |
| GET | /api/status | routes/dashboard.js | user | none | status map. Admin gets every field; others get only type, online, playerCount, playerList, maxplayers, ping, sessionName, joinAddress, session, port, tags (data/sanitize.js) | no | no |
| GET | /api/status/latest | routes/dashboard.js | user | none | same as /api/status | no | no |
| GET | /api/operations | routes/dashboard.js | user | none | allOperations() (what each server is busy with) | no | no |
| GET | /api/system-stats | routes/dashboard.js | user | none | getSystemStats() result | no | no |
| GET | /api/server-stats | routes/dashboard.js | user | none | `[]` when polling.enableServerStats is off or on error; else the cached per-server resource stats array | no | no |
| GET | /api/storage | routes/dashboard.js | admin | none | getStorage() (cached; includes install paths) | no | no |
| GET | /api/roles/ | routes/roles.js | operator + perm `roles.manage` | none | `{roles[] (with users count), permissions[], groups, commandPresets}` | no | no |
| POST | /api/roles/ | routes/roles.js | operator + perm `roles.manage`; cannot grant permissions the actor lacks; command-scope change only by admin | body `{name (1-40 chars), permissions[], commandScope{mode: all/allow/deny, patterns[] up to 50 of up to 64 chars}}` | role JSON; 400 `bad_role`; 403 `role_escalation` | no | no |
| PUT | /api/roles/:id | routes/roles.js | operator + perm `roles.manage`; actor must hold the role as it is now and as it will be | body: any of `name`, `permissions`, `commandScope` | role JSON; 404 `no_role`; 409 `role_locked` for built-ins | no | no |
| DELETE | /api/roles/:id | routes/roles.js | operator + perm `roles.manage`; actor must hold all of the role | none | `{success:true}`; 409 `role_in_use` if any account holds it | no | no |
| POST | /api/control/:serverName/:action | routes/control.js | operator + perm `server.control` (start, stop, restart), `server.update` (update, update-reboot), `server.console` (rcon) | action in {start, restart, stop, update, update-reboot, rcon}. startNow and stopNow are refused with 400 `Invalid action`. body: update and update-reboot take `{proceedWithoutBackup: true}` (only a literal true counts); rcon takes `{command}` | start, stop and restart answer with the runDetached result; update answers `{success, message}`; rcon answers `{success, response}`; 400 missing command; 403 `command_denied` (command scope); 409 already running | no | no |
| GET | /api/control/:serverName/update/status | routes/control.js | operator + perm `server.update` | none | `{history[last 5, newest first], latest, healthTimeoutMin, rollback}` | no | no |
| POST | /api/control/:serverName/update/rollback | routes/control.js | operator + perm `server.update` | body `{restart}` (only literal true restarts) | 202 runDetached start result | no | no |
| GET | /api/server/:serverName/backups | routes/operations.js | operator + perm `server.backup` | none | backupOverview + `replication` + `destinations[{id, name, type, enabled}]` | no | no |
| POST | /api/server/:serverName/backups | routes/operations.js | operator + perm `server.backup` | body `{mode?: stop/live, reason?: string up to 200}` | 202 runDetached start result (the backup is reported later on the live stream and in the activity log) | no | no |
| POST | /api/server/:serverName/backups/recompress | routes/operations.js | operator + perm `server.backup` | body `{format: zip/zstd/xz, level: fast/balanced/max, ids?: up to 200 ids}`; all ids checked before any work | 202 runDetached start result; per-backup results reported later | no | no |
| GET | /api/server/:serverName/backups/offsite/:destId | routes/operations.js | operator + perm `server.backup` | path destId | `{backups: listRemote}` | no | no |
| POST | /api/server/:serverName/backups/offsite/:destId/sync | routes/operations.js | operator + perm `server.backup` | path destId | backfill result | no | no |
| POST | /api/server/:serverName/backups/offsite/:destId/:id/fetch | routes/operations.js | operator + perm `backup.restore` (NOT in catalog: admin only in effect) | path destId, id | fetchRemote result (copies a remote backup to the local folder) | no | no |
| DELETE | /api/server/:serverName/backups/:id | routes/operations.js | operator + perm `backup.delete` (NOT in catalog: admin only in effect) | path id | `{success:true}` | no | no |
| POST | /api/server/:serverName/backups/:id/restore | routes/operations.js | operator + perm `backup.restore` (admin only in effect) | body `{safety (default true), confirm: true}` with safety, or `{confirmName: exact server name}` (required without safety); `allowShared`, `restart` (literal true) | 202 runDetached start result | no | no |
| PUT | /api/server/:serverName/backups/settings | routes/operations.js | operator + perm `backup.settings` (admin only in effect) | body keys: `paths`, `mode` (auto/stop/live), `format`, `level`, `keepCount` (1-3650), `keepDays` (0-3650), `keepDaily`, `keepWeekly`, `keepMonthly` (0-3650), `keepManual` (0-500), `maxTotalBytes` (1000000 to 10000000000000, or null), `skipUnchanged`, `beforeUpdate` (bool or null) | backupOverview JSON; 400 with codes `bad_mode`, `bad_format`, `bad_level`, `bad_number`, `bad_bool` | no | no |
| GET | /api/server/:serverName/options | routes/operations.js | operator + perm `server.control` | none | `{autoRestart, autoStart, restartWhenUnresponsive, unresponsiveMinutes, recovery}` | no | no |
| PUT | /api/server/:serverName/options | routes/operations.js | operator + perm `server.options` (NOT in catalog: admin only in effect) | body: `autoRestart`, `autoStart`, `restartWhenUnresponsive` (bool); `unresponsiveMinutes` (int 1-240) | same shape as GET | no | no |
| GET | /api/schedules | routes/operations.js | operator + perm `schedules.view` | none | scheduler task list, filtered to tasks that touch the caller's servers | no | no |
| POST | /api/schedules | routes/operations.js | operator + perm `schedules.manage` (NOT in catalog: admin only in effect) | body: task object (passed to services/scheduler.js addTask; shape UNKNOWN) | task JSON; error `{error}` with err.status or 500 | no | no |
| PUT | /api/schedules/:id | routes/operations.js | operator + perm `schedules.manage` (admin only in effect) | body: task patch | task JSON; 404 if no such schedule | no | no |
| DELETE | /api/schedules/:id | routes/operations.js | operator + perm `schedules.manage` (admin only in effect) | none | `{success:true}`; 404 | no | no |
| POST | /api/schedules/:id/run | routes/operations.js | operator + perm `schedules.manage` (admin only in effect) | none | 202 `{started:true}`; the run continues in the background | no | no |
| GET | /api/server/:serverName/logs | routes/operations.js | operator + perm `server.logs` | none | list of logs (the `path` field is removed) | no | no |
| GET | /api/server/:serverName/logs/:id | routes/operations.js | operator + perm `server.logs` | query `search` (text), `since` (number), `lines` (default 300) | readLog or searchLog result; secrets masked unless the caller is admin; 404 | no | no (poll with `since`) |
| GET | /api/server/:serverName/players | routes/operations.js | operator + perm `server.players` | none | playersFor(server) result + `unnamed` count | no | no |
| GET | /api/server/:serverName/player-admin | routes/operations.js | operator + perm `server.players` | none | `{...capabilities, lists[], listError, running, canBan, canKick}` | no | no |
| POST | /api/server/:serverName/players/kick | routes/operations.js | operator + perm `players.kick` | body `{player, reason}` | kickPlayer result; PlayerAdminError status and code | no | no |
| POST | /api/server/:serverName/players/ban | routes/operations.js | operator + perm `players.ban` | body `{player, reason}` | banPlayer result | no | no |
| POST | /api/server/:serverName/players/unban | routes/operations.js | operator + perm `players.ban` | body `{player}` | unbanPlayer result | no | no |
| POST | /api/server/:serverName/player-lists/:list | routes/operations.js | operator + perm `players.ban` | body `{player, level?}` | addToList result | no | no |
| PUT | /api/server/:serverName/player-lists/admins/:player/level | routes/operations.js | operator + perm `players.ban` | body `{level}` (Minecraft op level 1-4) | setOpLevel result | no | no |
| DELETE | /api/server/:serverName/player-lists/:list/:player | routes/operations.js | operator + perm `players.ban` | none | removeFromList result | no | no |
| GET | /api/server/:serverName/checklist | routes/operations.js | operator + perm `server.control` | query `firewall=0` skips the firewall check | `{items, ...summary}` | no | no |
| GET | /api/server/:serverName/network | routes/operations.js | operator + perm `server.control` | query `refresh=1` forces a fresh firewall read | `{lan[] (with join address), firewall, router}` | no | no |
| POST | /api/server/:serverName/network/firewall-rule | routes/operations.js | operator; NO perm guard, instead an inline `role === "admin"` check (403 `forbidden`) | body `{publicNetworks: bool, dryRun: bool}` | `{changed:false, ...plan}` for dryRun; else `{changed, ...plan, firewall}`. Runs elevated commands (Windows UAC prompt) | no | no |
| GET | /api/metrics/system | routes/operations.js | operator + perm `metrics.view` | query `range` (key of RANGES; default 24h) | readSeries("system") | no | no |
| GET | /api/server/:serverName/metrics | routes/operations.js | operator + perm `metrics.view` | query `range` | readSeries("server:<name>") | no | no |
| GET | /api/server/:serverName/player-stats | routes/operations.js | operator + perm `server.players` | query `days` (1-90, default 7) | statsFor(name, days) | no | no |
| GET | /api/activity | routes/operations.js | operator + perm `activity.view` | query `limit` (up to 500, default 100), `types` (comma list), `server` | recentActivity list, filtered by server access; 403 `forbidden_server` | no | no |
| GET | /api/activity/search | routes/operations.js | operator + perm `activity.view` | query `q` (up to 200 chars), `types`, `level`, `server`, `from`, `to`, `order` (asc or desc), `limit`, `offset` | searchActivity result (filter-menu values included) | no | no |
| GET | /api/activity/export | routes/operations.js | admin | query `format` (csv or jsonl), `from`, `to`, `types`, `server` | attachment `godlypanel-activity-YYYY-MM-DD.csv` (UTF-8 BOM) or `.jsonl` | no | file download, not SSE |
| GET | /api/server/:serverName/overview | routes/operations.js | operator + perm `server.control` | none | `{name, type, hasRcon, hasUpdate, autoRestart, autoStart}` | no | no |
| GET | /api/my-servers | routes/operations.js | operator | none | array of server names the caller may access | no | no |
| GET | /api/server/:serverName/files/list | routes/files.js | operator + perm `files.view` | query `path` (relative; default root) | list() result | no | no |
| GET | /api/server/:serverName/files/read | routes/files.js | operator + perm `files.view` | query `path` | readText result (JSON) | no | no |
| GET | /api/server/:serverName/files/download | routes/files.js | operator + perm `files.view` | query `path`. A folder is zipped into a temp folder first | attachment (file as-is, or zip of a folder); temp removed after send | no | file download |
| PUT | /api/server/:serverName/files/write | routes/files.js | operator + perm `files.edit` | body `{path, content: string}`. Launcher extensions (.bat .cmd .ps1 .vbs .vbe .js .jse .wsf .exe .com .scr .msi .lnk .dll) are admin only (403 `restricted_type`) | `{success, ...}` | no | no |
| POST | /api/server/:serverName/files/mkdir | routes/files.js | operator + perm `files.edit` | body `{path}` (launcher-name rule applies) | `{success:true}` | no | no |
| POST | /api/server/:serverName/files/rename | routes/files.js | operator + perm `files.edit` | body `{from, to}` (launcher-name rule on `to`) | `{success:true}` | no | no |
| POST | /api/server/:serverName/files/upload | routes/files.js | operator + perm `files.edit` (guard runs before multer) | multipart field `file`, 100 MB max, written to disk. Query `dir`. Launcher-name rule on the original file name | `{success, ...result}` | yes | no |
| POST | /api/server/:serverName/files/extract | routes/files.js | operator + perm `files.edit` + inline admin check (403 `forbidden`) | body `{path}` (a zip) | `{success, ...result}` (`files` count) | no | no |
| POST | /api/server/:serverName/files/delete | routes/files.js | operator + perm `files.delete` | body `{path}`. Moved to the trash, not removed | `{success, ...result}` | no | no |
| GET | /api/server/:serverName/files/trash | routes/files.js | operator + perm `files.delete` | none | `{items}` | no | no |
| POST | /api/server/:serverName/files/trash/restore | routes/files.js | operator + perm `files.delete` | body `{id}` | `{success, path, ...}` | no | no |
| POST | /api/server/:serverName/files/trash/purge | routes/files.js | operator + perm `files.delete` | none | `{success, removed}`; empties the whole trash | no | no |
| GET | /api/users/ | routes/users.js | admin | none | `list()` accounts (passwordHash removed) | no | no |
| GET | /api/users/sessions | routes/users.js | admin | none | `{sessions[]}` for every account | no | no |
| DELETE | /api/users/sessions/:id | routes/users.js | admin | path id | `{success:true}`; 404 `not_found` | no | no |
| DELETE | /api/users/:id/sessions | routes/users.js | admin | path id | `{revoked: n}`; 404 if no such account | no | no |
| GET | /api/users/invite | routes/users.js | admin | none | inviteStatus() (community code) | no | no |
| PUT | /api/users/invite | routes/users.js | admin | body `{enabled, expiresInDays, maxJoins, regenerate}` | updateInvite result; 400 `{error}` | no | no |
| POST | /api/users/ | routes/users.js | admin | body `{username (3-32 of A-Za-z0-9._-), password (8+ chars, 72 bytes max, not a common one, not the username), role (known id; default guest), servers?}` | created account (no hash); 400 `{error}` | no | no |
| PUT | /api/users/:id/role | routes/users.js | admin | body `{role}`; last-admin guard | account; live streams for that user dropped | no | no |
| PUT | /api/users/:id/servers | routes/users.js | admin | body `{servers: [names] or null}` | account | no | no |
| PUT | /api/users/:id/server-roles | routes/users.js | admin | body `{serverRoles: {server: roleId} or null}` (no `admin` role per server) | account | no | no |
| PUT | /api/users/:id/disabled | routes/users.js | admin | body `{disabled: bool}`; last-admin guard | account | no | no |
| PUT | /api/users/:id/password | routes/users.js | admin | body `{password}` (admin sets it; no current password needed) | account; bumps sessionVersion, so the user's sessions end | no | no |
| DELETE | /api/users/:id | routes/users.js | admin | path id; last-admin guard | `{success:true}` | no | no |
| GET | /api/updates/panel | routes/updates.js | admin | none | updateStatus + `download` state + `downloadFolder` + `selfUpdate` info | no | no |
| POST | /api/updates/panel/check | routes/updates.js | admin | none | same shape as GET, after a fresh check | no | no |
| POST | /api/updates/panel/download | routes/updates.js | admin | none | 202 downloadPanelUpdate result; progress on GET and the live stream | no | no |
| POST | /api/updates/panel/install | routes/updates.js | admin | none | 202 startInstall result; the app replaces itself and restarts a little later | no | no |
| POST | /api/updates/panel/update-result/dismiss | routes/updates.js | admin | none | `{success:true}` | no | no |
| GET | /api/community/ | routes/community.js | admin | none | communityStatus() | no | no |
| PUT | /api/community/ | routes/community.js | admin | body: community settings (saveCommunitySettings) | result JSON; 400 `{error}` | no | no |
| POST | /api/community/cloudflared/install | routes/community.js | admin | body `{acceptDownload: true}` needed when not installed (409 `cloudflared-not-installed` otherwise) | communityStatus; 502 on download failure | no | no |
| POST | /api/community/enable | routes/community.js | admin | none | setCommunityEnabled(true) result | no | no |
| POST | /api/community/disable | routes/community.js | admin | none | setCommunityEnabled(false) result | no | no |
| GET | /api/batch-files/by-server/:serverName | routes/batchFiles.js | admin | path (name trimmed); 404 if the server has no start script | start script as text/plain | no | no |
| POST | /api/batch-files/by-server/:serverName | routes/batchFiles.js | admin | body `{content: string}` | `{success:true, message}`; writes a history version | no | no |
| GET | /api/server/:serverName/mods | routes/mods.js | admin | none | listMods(server) | no | no |
| POST | /api/server/:serverName/mods/upload | routes/mods.js | admin; server must be fully stopped (409 `server_running`) | multipart field `mod`, 500 MB max, written to disk | `{success, ...result}` | yes | no |
| POST | /api/server/:serverName/mods/install | routes/mods.js | admin; server must be stopped | body `{input: string up to 2000 chars, trusted?: bool, assetName?: string}`; 400 `unrecognised` or `source_not_supported` | `{success, installed, unverified, skipped}` | no | no |
| GET | /api/server/:serverName/mods/lock | routes/mods.js | admin | none | `{entries, drift:{changed, missing, untracked}, orphans}` | no | no |
| GET | /api/server/:serverName/mods/updates | routes/mods.js | admin | none | `{updates}` (asks the sources; changes nothing) | no | no |
| GET | /api/server/:serverName/mods/manifest | routes/mods.js | admin | none | buildManifest result (what a player's client should have) | no | no |
| GET | /api/server/:serverName/mods/client-pack | routes/mods.js | admin | query `format`: zip, list or mrpack (default per game) | attachment (zip, list or Modrinth pack); temp removed after send | no | file download |
| GET | /api/server/:serverName/mods/share | routes/mods.js | admin | none | `{enabled, token, createdAt, path, mrpack}` | no | no |
| PUT | /api/server/:serverName/mods/share | routes/mods.js | admin | body `{enabled: bool}` | shareBody | no | no |
| POST | /api/server/:serverName/mods/share/rotate | routes/mods.js | admin | none | shareBody with a new token | no | no |
| POST | /api/server/:serverName/mods/update | routes/mods.js | admin; server must be stopped | body `{id: string up to 600 chars}` | `{success, ...applyUpdate result}` | no | no |
| POST | /api/server/:serverName/mods/workshop | routes/mods.js | admin; server must be stopped | body `{id}` (Steam Workshop item) | `{success, ...}` | no | no |
| POST | /api/server/:serverName/mods/thunderstore | routes/mods.js | admin; server must be stopped | body `{package}` | `{success, ...}` | no | no |
| POST | /api/server/:serverName/mods/script-id | routes/mods.js | admin; server must be stopped | body `{id}` | `{success, ...}` | no | no |
| PUT | /api/server/:serverName/mods/enabled | routes/mods.js | admin; server must be stopped | body `{id: string, enabled: bool}` | `{success:true}` | no | no |
| POST | /api/server/:serverName/mods/remove | routes/mods.js | admin; server must be stopped | body `{id: string}`; lock entry forgotten | `{success:true}` | no | no |
| GET | /api/settings/ | routes/settings.js | admin | none | `{config (raw), resolved, fields: FIELD_SPECS, secrets (name: bool), paths{dataDir, configFile}, steamCmdInstalled, notificationEvents}` | no | no |
| POST | /api/settings/notifications/test | routes/settings.js | admin | none | sendTest result (per channel) | no | no |
| POST | /api/settings/notifications/check-disks | routes/settings.js | admin | none | `{low}` | no | no |
| POST | /api/settings/check-folder | routes/settings.js | admin | body `{path, blankUsesConfigured?: bool, blankUses?: "backups"}` | inspectFolder result | no | no |
| PUT | /api/settings/ | routes/settings.js | admin | body: partial config (patchConfig deep-merges one level). `paths.serversRoot` must pass inspectFolder | `{success, config, issues, restartRequired}`; 400 `{error}` | no | no |
| PUT | /api/settings/secrets | routes/settings.js | admin | body: only these string keys are read: discordWebhookUrl, discordUpdateWebhookUrl, curseForgeApiKey, fixedRconPassword, alertWebhookUrl, auditWebhookUrl, smtpPassword, discordBotToken. None given = 400 | `{success, secrets}` (booleans only) | no | no |
| GET | /api/settings/access | routes/settings.js | admin | none | `{port, bindAll, local, addresses[] (with url, mesh), allowCgnat, tailscale}` | no | no |
| GET | /api/settings/discord-bot | routes/settings.js | admin | none | botState() | no | no |
| GET | /api/settings/checklist | routes/settings.js | admin | none | `{items, ...summary}` | no | no |
| GET | /api/settings/backup-destinations | routes/settings.js | admin | none | `{destinations}` | no | no |
| POST | /api/settings/backup-destinations | routes/settings.js | admin | body: destination config (saveDestination) | 201 saved destination | no | no |
| POST | /api/settings/backup-destinations/test | routes/settings.js | admin | body `{id}` (tests the saved one) or the form's values | testDestination result | no | no |
| POST | /api/settings/backup-destinations/retry | routes/settings.js | admin | none | retryReplication result | no | no |
| POST | /api/settings/backup-destinations/check | routes/settings.js | admin | none | `{behind}` | no | no |
| PUT | /api/settings/backup-destinations/:id | routes/settings.js | admin | body: destination config | saved destination | no | no |
| DELETE | /api/settings/backup-destinations/:id | routes/settings.js | admin | path id | `{success:true}` | no | no |
| POST | /api/settings/storage/rescan | routes/settings.js | admin | none | 202 `{started:true}`; the scan runs in the background | no | no |
| POST | /api/settings/steamcmd/install | routes/settings.js | admin | none. This route does not check a download consent flag (contrast routes/community.js) | `{success, path}`; 500 `{error}` | no | no |
| POST | /api/settings/import/legacy/preview | routes/settings.js | admin | body `{filePath}` (required) | previewLegacyImport result; 400 | no | no |
| POST | /api/settings/import/legacy | routes/settings.js | admin | body `{filePath, only?: array}` | importLegacyServers result; 400 | no | no |
| POST | /api/settings/import/scan | routes/settings.js | admin | body `{dir?}` (default serversRoot) | scanServersRoot result; 400 | no | no |
| GET | /api/settings/server-locations | routes/settings.js | admin | none | serverLocations() | no | no |
| GET | /api/settings/servers | routes/settings.js | admin | none | every server record (full entries). Fields used in scope include rconPassword, method, processName, startScriptPath, workingDir, installDir; complete field list UNKNOWN | no | no |
| DELETE | /api/settings/servers/:name | routes/settings.js | admin | path name | `{success:true}`; removes the registry entry and the pack link, files kept; 404 on any error | no | no |
| GET | /api/server/:serverName/window | routes/serverWindowRoutes.js (mounted in api.js) | admin | none | `{hasWindows, requested, effective, defaultMode, launch, launchProblem, hasScript, hasLog}` | no | no |
| POST | /api/server/:serverName/launch/detect | routes/serverWindowRoutes.js | admin | none | deriveLaunch result (reads the start script, saves nothing) | no | no |
| POST | /api/server/:serverName/launch/capture | routes/serverWindowRoutes.js | admin | none | captureLaunch result (copies from the running process, saves nothing) | no | no |
| PUT | /api/server/:serverName/launch | routes/serverWindowRoutes.js | admin | body `{exe (absolute, must end .exe, must exist), args (single line, 8000 chars max), cwd (must exist and sit in allowed roots), priority (low, belowNormal, normal, aboveNormal, high, realtime)}` | `describe(...)`; 400 `{error}` | no | no |
| PUT | /api/server/:serverName/window-mode | routes/serverWindowRoutes.js | admin | body `{mode}`: the value `default`, or one of WINDOW_MODES (defined in services/serverWindows.js, not read) | describe + `skipped`, `appliedNow`, `requestedMode`; 400 `no_launch` or `bad_launch` | no | no |
| POST | /api/server/:serverName/windows/:action(hide\|show) | routes/serverWindowRoutes.js | admin | path action `hide` or `show` | `{success:true}` (hide) or `{success, restored}` (show) | no | no |
| GET | /api/server/:serverName/log | routes/serverWindowRoutes.js | admin | query `offset` (integer) | readServerLog result (captured console output) | no | no |
| GET | /api/server/:serverName | routes/api.js | admin | none | `{name, type, configNames, hasUpdate, hasRcon, hasAutoUpdate, autoUpdateEnabled}` | no | no |
| POST | /api/server/:serverName/auto-update | routes/api.js | admin | body `{enabled: bool}`; 400 if the server has no update configured | `{success, autoUpdateEnabled}` | no | no |
| PUT | /api/server/:serverName/tags | routes/api.js | admin | body `{tags: string[]}`; each tag 1-24 chars of letters, digits, space, dot, dash, underscore; max 10; case-insensitive dedupe | `{tags}`; 400 `bad_tag` or `too_many_tags` | no | no |
| PUT | /api/server/:serverName/session | routes/api.js | admin | body `{sessionLabel: string up to 100 chars}` (blank = automatic) | `{sessionLabel}` | no | no |
| GET | /api/ports | routes/api.js | admin | none | portsOverview() (every server and its ports) | no | no |
| GET | /api/server/:serverName/ports | routes/api.js | admin | none | describePorts + `running` | no | no |
| POST | /api/server/:serverName/ports/check | routes/api.js | admin | body `{ports}` | checkPorts result (live validation) | no | no |
| PUT | /api/server/:serverName/ports | routes/api.js | admin; 409 `server_running` | body `{ports}` | `{success, ...result, ...describePorts}`; 400 `port_conflict` | no | no |
| GET | /api/server/:serverName/removal | routes/api.js | admin | none | planRemoval + `running` | no | no |
| DELETE | /api/server/:serverName | routes/api.js | admin; 409 if running | body `{deleteFiles: bool, confirmName: exact server name}` | `{success, ...removed}`; 400 `confirm_mismatch` or `files_protected` | no | no |
| GET | /api/server/:serverName/history | routes/api.js | admin | none | `[{key, versions: n}]` for each settings file and the start script | no | no |
| GET | /api/server/:serverName/history/:key | routes/api.js | admin | path key | listVersions result; 404 `No such file.` | no | no |
| GET | /api/server/:serverName/history/:key/:id | routes/api.js | admin | path key, id | `{content}`; 404 `No such version.` | no | no |
| POST | /api/server/:serverName/history/:key/:id/restore | routes/api.js | admin; 409 if running | path key, id | `{success:true}`; the restore is itself a new version | no | no |
| GET | /api/server/:serverName/motd | routes/api.js | admin | none | readMotd + `running` | no | no |
| PUT | /api/server/:serverName/motd | routes/api.js | admin | body `{value}` | writeMotd result; MotdError status and code | no | no |
| POST | /api/server/:serverName/clone | routes/api.js | admin | body `{name, sessionName?, ports?}` | 202 startClone result (copy continues in background) | no | no |
| GET | /api/server/:serverName/rcon-password/rotation | routes/api.js | admin | none | describeRotation (preview of what changes) | no | no |
| POST | /api/server/:serverName/rcon-password/rotate | routes/api.js | admin | body `{confirm: true}` required (400 `not_confirmed` otherwise) | rotateRconPassword result | no | no |
| GET | /api/clone-jobs/:id | routes/api.js | admin | path id | job JSON; 404 | no | no |
| POST | /api/server/:serverName/export | routes/api.js | admin | body `{include: "saves" (default), secrets: false (default)}`; wrong types refused | 202 export job | no | no |
| GET | /api/export-jobs/:id | routes/api.js | admin | path id | job JSON; 404 | no | no |
| GET | /api/export-jobs/:id/download | routes/api.js | admin | path id | attachment, `application/octet-stream`, the `.gpserver` file, once only; 404 if not ready | no | file download |
| POST | /api/uploads/bundle | routes/api.js | admin | multipart field `bundleFile`, up to 20 GB, streamed to disk as `.part` | `stageUpload` result (`uploadId`, ...) | yes | no |
| POST | /api/import/plan | routes/api.js | admin | body: exactly one of `uploadId` or `path` (absolute, local, not UNC) | planImport result + `source` | no | no |
| POST | /api/import | routes/api.js | admin | body: `name` (required), `ports?` (object), exactly one of `uploadId` or `path` | 202 import job | no | no |
| GET | /api/import-jobs/:id | routes/api.js | admin | path id | job JSON; 404 | no | no |
| GET | /api/presets | routes/api.js | admin | none | listPresets() | no | no |
| POST | /api/server/:serverName/presets | routes/api.js | admin | body `{name}` | savePreset result | no | no |
| DELETE | /api/presets/:id | routes/api.js | admin | path id | `{success:true}`; 404 | no | no |
| POST | /api/server/:serverName/presets/:id/apply | routes/api.js | admin | body `{keepIdentity?: bool}` (default true) | `{success, ...}` | no | no |
| GET | /api/config/:serverName | routes/api.js | admin | query `file` (a settings-file name, or "Launch options") | `{content}` with any byte-order mark removed; 400 if no such file | no | no |
| POST | /api/config/:serverName | routes/api.js | admin | body `{fileName, content: string}`. A BOM is put back if the file had one | `{success, message}`; writes a .bak and a history version | no | no |
| POST | /api/uploads/modpack | routes/api.js | admin | multipart field `modpackZip`, 500 MB max, written to disk | `{uploadId, mcVersion, modLoaderFamily, modLoaderVersion, modCount, hasOverrides, packName}`; 400 if the loader is not neoforge, forge or fabric | yes | no |
| GET | /api/templates | routes/api.js | admin | none | listTemplates() | no | no |
| GET | /api/templates/:id/suggest | routes/api.js | admin | path id | suggestParams result (free ports; shared-install hint); 404 `{error}` | no | no |
| POST | /api/servers | routes/api.js | admin | body `{templateId, ...params}` | `{success, jobId}`; 409 when consent is needed (`steamcmd-not-installed`, `zip-download-not-accepted`, `web-download-not-accepted`); 400 otherwise | no | no |
| GET | /api/servers/create/:jobId | routes/api.js | admin | path jobId | job JSON; 404 `Unknown job.` | no | no |
| GET | /api/pack/:token/manifest.json | routes/communityPack.js | token (community listener only; any failure is a plain 404) | path token; 30 requests per visitor per minute | buildManifest result | no | no |
| GET | /api/pack/:token/mod-pack.zip | routes/communityPack.js | token (as above); 503 when 2 builds are already running | path token | attachment zip; temp folder removed after send | no | file download |
| GET | /api/pack/:token/mod-list.txt | routes/communityPack.js | token (as above) | path token | attachment list (game picks mods by id) | no | file download |
| GET | /api/pack/:token/mod-pack.mrpack | routes/communityPack.js | token (as above); Minecraft only, otherwise 404 | path token | attachment Modrinth pack | no | file download |

## Middleware

Mounting order. index.js mounts nothing; it only calls `createApp()`. The order below is from `buildApp()` in app.js, in the order the calls appear:

1. `createLanOnly(getConfig)` (middleware/lanOnly.js), global. Runs first, before body parsing, so a refused request never has its body read.
2. `securityHeaders` (middleware/securityHeaders.js), global.
3. `sameOriginOnly` (middleware/sameOrigin.js), global.
4. Request logger (inline, app.js), skipped when `quiet` is set (tests only).
5. `express.json()` and `express.urlencoded({extended: true})` (Express defaults; app.js sets no explicit limit, so the body-size limit is UNKNOWN from this code).
6. `attachUser` (middleware/auth.js), global. Sets `req.user` and `req.sid` from the `gp_session` cookie.
7. `auditActions` (services/auditTrail.js, not read), global.
8. Route groups: `/api/setup` (per-route `loopbackOnly`), `/api/auth` (per-route `loginGuard`, `requireViewer`, `passwordChangeGuard`), then `createPanelRouter()` with, in order: `/api/art` user; `/api/appearance` user (admin per route); `/api/roles` operator; `/api` user (dashboard); `/api` operator (control); `/api` operator (operations); `/api` operator (files); `/api/users` admin; `/api/updates` admin; `/api` admin (mods); `/api/settings` admin; `/api/community` admin; `/api/batch-files` admin; `/api` admin (api.js, which mounts serverWindowRoutes at `/server/:serverName`).
9. `providePanelApi(panelRouter)` (services/communityListener.js, not read) reuses the same router on the community listener.
10. `/api/*` catch-all 404 JSON.
11. Static UI from `ui/build` with `Cache-Control` per file type, then `app.get("*")` SPA fallback (503 text when no build).
12. Error handler (last): hides stack traces; JSON `{error}`.

Route-level guards are applied per route, after the mount-level guards, in the order written in each route file. For multipart routes the permission or admin check runs before multer writes anything to disk (`requirePermission` or `requireRole` comes before `singleFile(...)` in the argument list).

### middleware/lanOnly.js

- Order of mounting in app.js: step 1 (global, first; before body parsing).
- Purpose: refuses any connection that does not come from a local address. Allowed IPv4: 127/8, 10/8, 172.16/12, 192.168/16, and by default 100.64/10 (CGNAT, `network.allowCgnat`) and 169.254/16 (`network.allowLinkLocal`). Plus `network.extraAllowedCidrs` and exact IPs. IPv6 allowed: `::1`, fc00::/7, fe80::/10. Every other IPv6 address is refused, including global ones.
- Also refuses requests carrying `cf-connecting-ip` or `cf-ray` (tunnel) with 403 `tunnel_refused`. Deletes `x-forwarded-for`, `x-real-ip` and `x-forwarded-host` before anything else reads them.
- Host-header check: the Host must be an IP literal, `localhost`, this PC's own name (`os.hostname()`), `<name>.local`, a Tailscale name set by `setOwnMeshNames`, or one of `network.extraAllowedHosts`. Otherwise 400 `bad_host`. This blocks DNS rebinding.
- Refusals for browser page requests are HTML pages; API and script requests get JSON `{error, code}`.
- Security relevance: this is the outermost gate. Config is read live through `getConfig()`, so toggles apply without a restart. Bind address (`http.bindAll`) is separate; see index.js.

### middleware/securityHeaders.js

- Order of mounting in app.js: step 2 (global, after lanOnly).
- Purpose: sets CSP (`default-src 'self'`, `script-src 'self'`, `style-src 'self' 'unsafe-inline'`, `img-src 'self' data: blob:`, `font-src 'self' data:`, `connect-src 'self'`, `object-src 'none'`, `base-uri 'self'`, `form-action 'self'`, `frame-ancestors 'none'`), `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy` (camera, microphone, geolocation, payment, usb, serial, bluetooth all off), `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin`.
- Security relevance: limits what a bug or hostile page can make the browser do. Sent on every response, including API responses.

### middleware/sameOrigin.js

- Order of mounting in app.js: step 3 (global, after securityHeaders and before body parsing).
- Purpose: CSRF defence for POST, PUT, PATCH and DELETE only. Reads `Sec-Fetch-Site` when present (accepts `same-origin` or `none`); otherwise compares the `Origin` host with the `Host` header. Refuses with 403 `cross_origin`.
- `GHP_ALLOW_ORIGINS` (comma list, env var) adds origins accepted when the check fails (developer flow).
- Requests with neither header (scripts, the Discord bot, tests) pass this check and must still present a session cookie or login.
- Security relevance: with the cookie set to SameSite=Strict, this covers same-site, different-port pages (for example a game server's web map on the same PC).

### middleware/auth.js

- Order of mounting in app.js: `attachUser` is step 6 (global, after body parsing). `requireRole`, `requireViewer` and `requireOperator` are mounted per route group in the panel router (steps 8). `loopbackOnly` is a per-route guard on `/api/setup`. `issueSession` and `endSession` are called from the auth and setup routes.
- Purpose: sessions and role gates. Exports `attachUser`, `requireRole(...roles)`, `requireViewer`, `requireOperator`, `loopbackOnly`, `issueSession`, `endSession`, `clearSession`, `isSecureRequest`, `clientAddress`, `normaliseIp`, `COOKIE_NAME` (`gp_session`).
- Token: HS256 JWT, signed with `jwtSecret` from secrets.json. Claims: `sub` (user id), `u` (username), `role`, `sv` (sessionVersion), `sid` (session id), with `exp` 7 days.
- Cookie: `gp_session`, HttpOnly, SameSite=Strict, Path=/, maxAge 7 days. `Secure` is set only when the request came through https (`x-forwarded-proto: https` or `cf-ray`), and `issueSession` is called without `secure` on the login and setup routes, so those cookies are not Secure (UNKNOWN whether the upgrade path differs in practice; code read only).
- Per request: parses the cookie by hand (a malformed escape gives no user). Verifies the JWT, then re-reads the account: refused if missing, disabled, or `sessionVersion` differs from the token. Then checks the session record (`sid`) belongs to the account. Calls `touchSession`. Tokens from before sessions existed are upgraded in place.
- `requireViewer`: any signed-in user whose role still exists. `requireOperator`: signed in and the role or any per-server role grants at least one permission (`admin` always does). `requireRole`: exact role match. Each returns 401 `unauthenticated` or 403 `forbidden`.
- `loopbackOnly`: compares the socket peer address with 127.0.0.1 or ::1. Used for first-run setup only, so a LAN visitor cannot claim the admin account. Returns 403 `setup_local_only`.
- Security relevance: the role is re-read from the store on every request, not trusted from the token, so demotion and disabling take effect at once. `requireRole` checks `req.user.role` only. The `permissions.js` layer adds the server limit.

### middleware/permissions.js

- Order of mounting in app.js: not mounted globally. `requirePermission` is applied per route (routes/control.js, operations.js, files.js and roles.js). `can`, `canAccessServer` and `describeAccess` are called from route handlers (for example the activity, backup and player routes, and `/api/auth/me`).
- Purpose: the permission model. Built-in roles: `admin` (null = everything), `moderator` (MODERATOR_PERMISSIONS: control, console, update, backup, logs, players, kick, ban, activity.view, schedules.view, metrics.view), `guest` (nothing). Custom roles come from roleStore.
- `roleIdFor(user, serverName)`: a per-server role applies on that server, except one whose value is `admin`.
- `can(user, permission, serverName)`: role's Set has the name (admin always true).
- `canAccessServer(user, serverName)`: admin, or the account has no server list, or the name is on its list.
- `describeAccess(user)`: names only, for the UI (`/api/auth/me`).
- `requirePermission(permission)`: 401 `unauthenticated`; 403 `forbidden`; 403 `forbidden_server` when the server is outside the account's list.
- Security relevance: permission names used in guards that are not in the catalog (`backup.restore`, `backup.delete`, `backup.settings`, `schedules.manage`, `server.options`) can never match a non-admin role. See Key findings.

### middleware/loginLimiter.js

- Order of mounting in app.js: not global. `loginGuard` runs on `POST /api/auth/login` (routes/auth.js, step 8); `passwordChangeGuard` runs on `POST /api/auth/change-password` after `requireViewer`.
- Purpose: brute-force limit on sign-in and password change. In-memory `Map`; window 10 minutes; key by address and by account (lower-cased name, or user id for password change). Default limits: 8 failures per account, 30 per address. expired entries are pruned once the Map grows past 2000 entries.
- Two instances: `loginGuard` (sign-in, keyed by `req.body.username`) and `passwordChangeGuard` (keyed by user id). A failure against one does not lock the other. 429 `rate_limited` with Retry-After.
- Restarting the panel clears the limits (documented in the file as acceptable on a LAN).
- Security relevance: the community listener counts per visitor address (`communityClientIp`). The bcrypt compare for an unknown account uses a dummy hash, so timing does not reveal which usernames exist.

### middleware/uploadErrors.js

- Order of mounting in app.js: not global. Used per upload route, always after the permission or admin guard and before the handler (routes/files.js, mods.js, api.js, appearance.js).
- Purpose: `singleFile(upload, field, limitLabel)` wraps multer's `upload.single`. Maps `LIMIT_FILE_SIZE` to 413 `{error}`, `LIMIT_UNEXPECTED_FILE` to 400, and anything else to 400 with the multer message.
- Security relevance: size limits are enforced here per route (100 MB files, 500 MB mods and modpacks, 20 GB bundles, 12 MB appearance images, held in memory for appearance only).

## Util

LOC is the line count of each file (`wc -l`). Difficulty: 1 = straightforward, 2 = needs care with OS behaviour, 3 = Windows-specific or process-heavy.

| file | LOC | purpose | Windows-specific parts | rust difficulty (1-3) | suggested crate |
|---|---|---|---|---|---|
| util/archiveFormats.js | 42 | Maps zip, zstd and xz to bsdtar options and to level names (fast, balanced, max); recognises archive file endings | Output is passed to tar.exe (see tarZip.js); no OS logic | 1 | none (std) |
| util/async.js | 14 | `sleep(ms)` and `withTimeout(promise, ms, label)` with the timer cleared when the promise settles | none | 1 | tokio (time::timeout) |
| util/atomicJson.js | 70 | `writeJsonAtomic` (tmp file, fsync, copy old to .bak, rename over target) and `readJson` (strict mode: EACCES/EPERM/EBUSY error, SyntaxError falls back to .bak); `createWriteQueue` serialises writes | Rename over an existing file relies on NTFS (Node `fs.rename` replaces); EACCES/EPERM/EBUSY codes are Windows lock errors | 2 | serde_json, std::fs (rename replaces on Windows), tempfile (optional); fsync via File::sync_all |
| util/discordRole.js | 12 | Turns a saved admin role (mention or bare id) into a digits-only id and a `<@&id>` mention | none | 1 | regex |
| util/downloadVerified.js | 76 | Streams a download to `dest.partial`, hashes it (sha256, sha1, sha512), checks size and an optional redirect check, renames into place; deletes the partial on failure | none (paths are plain); the rename into place is the NTFS replace | 2 | reqwest (stream), sha2 (sha1, sha512 via sha1/sha2), tokio::fs |
| util/imageMeta.js | 96 | Sniffs PNG and JPEG from bytes, reads width and height, and gives fit advice (never a rejection) | none | 1 | none (hand parser) or imagesize |
| util/launchOptions.js | 29 | Pure functions: read a flag value from a launch line (`-flag value`, `-flag=value`, quoted forms), `?Name=value` options, and `key=value` from .properties text | none | 1 | regex |
| util/lockDownDataDir.js | 80 | Limits the data folder to the running Windows account, SYSTEM and Administrators (icacls with well-known SIDs, marker file in state/); `lockDownPrivateDir` also hides the folder (attrib +H); never throws | icacls.exe, attrib.exe and whoami.exe run by full path from System32; SIDs S-1-5-18, S-1-5-32-544 and the user SID; the whole file is about Windows ACLs | 3 | windows-sys (SetNamedSecurityInfo or the ACL APIs) or keep calling icacls.exe via std::process::Command; windows-sys for SID lookup |
| util/managedFiles.js | 61 | Reads and writes config and launch-script files inside managed roots: checks the path, copies the old file to .bak, writes via a temp file (`name.<pid>.tmp`) and renames; falls back to an in-place write; records a history version; maps errors to HTTP | Falls back to in-place write on EPERM, EBUSY, EACCES or EXDEV (Windows share and lock behaviour); ENOENT handled | 2 | std::fs; the history store is in services (not read) |
| util/passwordRules.js | 40 | Password rules: at least 8 characters (by code point), 72 bytes max (bcrypt limit), not in a short common list, not all one repeated character, not the username | none | 1 | none |
| util/portProbe.js | 33 | Tests whether a port is in use by binding it on TCP and UDP at 0.0.0.0 | Node error codes EADDRINUSE and EACCES are treated as "busy"; any other error counts as free | 2 | std::net (TcpListener, UdpSocket); tokio::net for async |
| util/publicAddress.js | 20 | Keeps just the host from a typed public address (strips scheme, path, port); accepts IPv4 or hostname, else null | none | 1 | regex or url |
| util/rawFs.js | 20 | Chooses Electron's `original-fs` when present so that `*.asar` files are seen as files, not folders | Electron-only workaround for app.asar; no equivalent exists in a Rust build | 1 | none (not needed in Rust) |
| util/releaseVersions.js | 40 | Semver ordering including pre-releases (0.1.0-alpha.2 < 0.1.0-alpha.10 < 0.1.0); pulls a SHA-256 for a named asset out of release notes | none | 1 | semver |
| util/safePath.js | 52 | Allowed roots: configured servers root plus each server's installDir and workingDir. Resolved, lower-cased, trailing separator removed. `..` cannot escape; refusal code `path_not_allowed` | Case-insensitive path comparison (Windows); drive letters; `path.resolve` behaviour; the root set comes from config and the server store | 2 | std::path, dunce (strip \\?\ prefix), lower-case compare |
| util/scriptPorts.js | 18 | Finds game, query and RCON ports in a start script's flags (port, publicport, serverport, queryport, reliableport, rconport) | none | 1 | regex |
| util/steamBranch.js | 9 | Returns SteamCMD args for a beta branch (`-beta name`) and for a mod (`+app_set_config app mod name`), only for plain names | none | 1 | none |
| util/tarZip.js | 138 | Creates, lists and extracts archives by running System32\tar.exe (bsdtar): zip, zstd and xz; lists names in Windows-1252; refuses names starting with `-`; refuses archive entries that would escape the destination (absolute, drive letter, `..`); detailed listing with type and size | Runs C:\Windows\System32\tar.exe by full path (Git's GNU tar on PATH cannot write zips); Windows-1252 code page for entry names; 6-hour timeout; 64 MB buffer | 3 | keep shelling out to tar.exe (exact behaviour), or zip, tar, zstd and xz2 crates with encoding_rs for Windows-1252 |
| util/updateSignature.js | 49 | Ed25519 signature check on the update manifest (label "GodlyPanel update manifest v1" plus the manifest bytes); signing helpers for release tooling; key as base64 SPKI | none (key handling is portable) | 2 | ed25519-dalek (with pkcs8 or spki for PEM and DER) |

Total util LOC: 899 across 19 files.

## Config and data stores

All writes to JSON stores go through `writeJsonAtomic` (util/atomicJson.js) unless noted. That function writes `<file>.tmp`, flushes it (`fsync`), copies the current file to `<file>.bak`, then renames the temp file over the target. Writes are serialised per store by `createWriteQueue`, which is valid because one process owns the data folder (the single-instance lock is in the Electron shell, not in this scope). JSON is written with tab indentation and a trailing newline. Reads use `readJson`: a missing file gives the fallback; with `strict` (accounts, roles, servers, config, secrets), a locked or unreadable file is an error rather than "empty", and a damaged file is replaced by its `.bak` copy.

Paths are from paths.js, read only for the locations (paths.js is outside scope). `dataDir` is `GHP_DATA_DIR`, falling back to `<cwd>/data`. `secretsDir` is `GHP_SECRETS_DIR` when set, else `dataDir`.

| file (in scope) | what it persists | format and location | schema summary | atomic-write handling |
|---|---|---|---|---|
| config/configSchema.js | Nothing on disk. Holds DEFAULTS (every setting's default), FIELD_SPECS (70 fields with type, min, max, enum values, restart flag, label), and `coerceConfig` (merge, clamp, warnings) | in-code only | `schemaVersion` = 1. Groups: http, network, paths, portAllocation, polling, storage, servers, discord, backups, gameUpdates, startup, metrics, updates, notifications (with email), recovery. Restart-required fields: `http.port` and `http.bindAll` only | not applicable (no file). Clamps out-of-range numbers rather than rejecting; unknown keys kept |
| config/configStore.js | Panel settings | JSON at `<dataDir>/config.json` | the config object above, `schemaVersion` 1. `getConfig()` fills blank paths: serversRoot to `<dataDir>/servers`, steamCmdPath to `<dataDir>/tools/steamcmd/steamcmd.exe`, backups.dir to `<dataDir>/backups`. A file from a newer schema is copied to `config.json.v<N>.bak` and defaults are used | writeJsonAtomic on create and on every patch; strict read on start |
| config/secretsStore.js | Secrets: signing key, password hashes (legacy only), webhooks, API keys, RCON password fixed value, SMTP and bot tokens, tunnel token, backup destination keys | JSON at `<secretsDir>/secrets.json` (default `<dataDir>/secrets.json`). One-time move from `<dataDir>/secrets.json` into secretsDir; legacy `.env` (`<dataDir>/.env`) migrated once if no secrets file exists. secrets folder made private with lockDownPrivateDir | keys: jwtSecret, adminPasswordHash, guestPasswordHash (legacy, cleared after migration), discordWebhookUrl, discordUpdateWebhookUrl, curseForgeApiKey, fixedRconPassword, alertWebhookUrl, auditWebhookUrl, smtpPassword, discordBotToken, cloudflareTunnelToken, destinationKeys (object by destination id). If jwtSecret is empty, 48 random bytes are generated and hex-encoded | writeJsonAtomic, then chmod 0600 (best effort; advisory on NTFS). The one-time move checks the copy matches before removing the original. The secrets folder is made private (lockDownPrivateDir) only when secretsDir differs from dataDir |
| data/appearanceStore.js | Dashboard look per game type: mode, colours, Steam app id, uploaded image record | JSON at `<dataDir>/appearance.json` (paths.appearanceFile). Image files themselves live in `<dataDir>/art` (paths.customArtDir, not read) | `{schemaVersion: 1, types: {<typeKey>: {mode: auto/color/image, color, color2, appId (digits), image: {file, contentType, width, height, bytes}, updatedAt}}}`. typeKey: lower-case `[a-z0-9][a-z0-9._-]{0,39}` | writeJsonAtomic; read non-strict (missing or damaged = empty) |
| data/roleStore.js | Custom roles. Built-in roles (admin, moderator, guest) are in code | JSON at `<dataDir>/roles.json` | `{schemaVersion: 1, roles: [{id: "r-" + 8 hex, name (1-40), permissions[] (catalog names only), commandScope {mode: all/allow/deny, patterns[] up to 50}}]}`. Bad entries are dropped one at a time on load with a warning | writeJsonAtomic; strict read (a broken file falls back to built-ins only, with a warning) |
| data/userStore.js | Accounts, password hashes, roles, per-server roles, session version, preferences | JSON at `<dataDir>/users.json` | `{schemaVersion: 1, users: [{id (uuid), username (3-32 of A-Za-z0-9._-), role, passwordHash (bcrypt, 12 rounds), sessionVersion (int), servers (null or list), serverRoles (null or {server: roleId}), disabled (bool), createdAt (ISO), prefs? {checklistDismissed, updateBannerDismissed, language}}]}`. First run: migrates `adminPasswordHash` and `guestPasswordHash` from secrets | writeJsonAtomic on every change; strict read |
| data/serverStore.js | The server registry: one record per game server (name, type, id, source, createdAt, plus install and run details) | JSON at `<dataDir>/servers.json` | `{schemaVersion: 1, servers: [record]}`. Record fields referenced in scope: name, type, id, createdAt, source, configPaths, configPath, startScriptPath, workingDir, installDir, updateAppId, rconPort, rconPassword, processName, method, launch {exe, args, cwd, priority, env}, windowMode, tags, sessionLabel. Complete field list UNKNOWN (defined by the creation services) | writeJsonAtomic; strict read; records frozen in memory |
| data/serverIntent.js | Whether each server is meant to be running (for crash recovery) | JSON at `<dataDir>/state/server-intent.json` | `{<serverName>: {desired: "running" or "stopped", at: epoch ms}}`. No schemaVersion | writeJsonAtomic through the queue; errors swallowed (`.catch(() => {})`) |
| data/serverOptions.js | Per-server automation settings and backup settings | JSON at `<dataDir>/state/server-options.json` | `{<serverName>: {autoRestart, autoStart, restartWhenUnresponsive, unresponsiveMinutes (default 10), backup: {paths, mode (auto), keepCount, keepDays, keepDaily, keepWeekly, keepMonthly, keepManual, skipUnchanged, beforeUpdate, format, level, maxTotalBytes}}}`. No schemaVersion. Read values are merged over defaults | writeJsonAtomic through the queue; read non-strict |
| data/sanitize.js | Nothing persisted. Strips the guest view of server status (see HTTP endpoints) | in-code only | fields kept for guests: type, online, playerCount, playerList, maxplayers, ping, sessionName, joinAddress, session, port, tags | not applicable |
| data/permissionCatalog.js | Nothing persisted. The permission names, moderator set and groups | in-code only | 17 names in PERMISSIONS; MODERATOR_PERMISSIONS (11); PERMISSION_GROUPS (7 groups). Five guard names used in routes are missing (see Key findings) | not applicable |
| data/portRules.js | Nothing persisted. Port-block helpers (companion port at offset 1, safe-port search with an async isTaken callback) | in-code only | functions only | not applicable |
| data/configSync.js | Nothing persisted. Per-map config folders for ARK: Survival Ascended maps that share one install | in-code only | `CONFIG_FOLDER` = "GodlyPanelConfigs"; ASA paths built with backslashes | not applicable |
| data/backupTemplates.js | Nothing persisted. Per-game list of what to back up (`BACKUP_TEMPLATES`) | in-code only, built from data/games (out of scope) | `base` values: working, install, abs, flag, property; `exclude` lists | not applicable |
| data/logTemplates.js | Nothing persisted. Per-game log locations (`LOG_TEMPLATES`) | in-code only, built from data/games (out of scope) | entries `{kind: dir or file, base, rel, label}` | not applicable |
| data/modTemplates.js | Nothing persisted. Mod adapter rules (`MOD_ADAPTERS`: folder, workshop, thunderstore, script-ids) and `validateModBlock` | in-code only, built from data/games (out of scope) | per-game `mods` blocks | not applicable |
| data/gameTemplates.js | Nothing persisted. Creation templates: `GAME_TEMPLATES` (one per game module), `SUPPORTED_MODLOADER_FAMILIES` (neoforge, forge, fabric), `getTemplate` | in-code only; the files are 1,406 lines and mostly per-game definitions | template object: id, name, install and params, ports, configs, postWrite hooks; one place generates `crypto.randomBytes(6)` as base64url for a password when no fixed one is given (line 489; the surrounding logic is not fully read) | not applicable |

Note: `paths.js` (not in scope) defines the other on-disk locations that these stores use: `logs/`, `uploads/`, `jobs/creation`, `jobs/update`, `state/build-versions.json`, `state/updates-history.json`, `state/auto-update-settings.json`, `state/discord-message-id.json`, `cache/art`, `servers` (default serversRoot). Those are the territory of the services files, not this inventory.

## Startup sequence

Environment variables read in scope: `GHP_PORT` (index.js; overrides the port), `GHP_ALLOW_ORIGINS` (sameOrigin.js; extra origins for unsafe requests), `GHP_UI_DIR` (app.js; a different UI build folder), `GHP_DATA_DIR` and `GHP_SECRETS_DIR` (read through paths.js, which is outside scope; they set the data and secrets folders), `SystemRoot` (lockDownDataDir.js and tarZip.js; locates System32 tools, default `C:\Windows`). Nothing else from `process.env` is read in scope.

Order as written in index.js (and app.js, which it imports):

1. Module evaluation. Imports run first, so module-level code runs: paths.js resolves the data and secrets folders from the environment, lanOnly.js captures `os.hostname()`, configStore.js and the stores compute their file paths.
2. Process handlers. `uncaughtException` logs, then exits with code 17 (the supervisor reads 17 as "stopped on purpose, restart me"). `unhandledRejection` logs only and keeps running.
3. `ensureDataDirs()` creates the data folder tree (paths.js).
4. `lockDownDataDir(paths.dataDir)` starts in the background, not awaited. On Windows it runs icacls to limit the folder to this account, SYSTEM and Administrators, and writes `state/folder-locked.json`. It logs the result and never fails the start.
5. `await createApp()`, which calls `loadStores()` then `buildApp()`. `loadStores()` loads, in this order: config (`initConfig`, strict), secrets (`initSecrets`), roles, users, sessions, community invite, community view, servers (`initServerStore`), `migrateSharedConfigs`, appearance, server intent, server options, scheduler, panel update, self update, presets, storage, then `initPollingState`. It logs a line if no admin exists yet (setup needed). Stores that are not in scope are described by their names only.
6. `buildApp()` builds the Express app: the middleware and routes listed in the Middleware section. No port is opened yet.
7. `config = getConfig()`. `PORT` is `GHP_PORT` if set and numeric, else `http.port` (default 8765). `HOST` is `0.0.0.0` when `http.bindAll` is true (the default), else `127.0.0.1`.
8. Timers are registered, but none starts yet (`registerTimer` only records them; `scheduleAll` starts them in step 12). Fourteen registrations:
   - `servers`: pollServers, every `polling.serversMs` (default 7500 ms).
   - `system-stats`: getSystemStats, broadcast as SSE `system_stats`, every `polling.systemStatsMs` (default 10000 ms).
   - `server-stats`: per-server resource stats, every `polling.serverStatsMs` (default 15000 ms). Runs only while an SSE client is connected or Discord is enabled. Gated by `polling.enableServerStats` (default true).
   - `build-check`: checkAndHandleUpdates, every `polling.buildCheckMs` (default 900000 ms). Gated by `polling.enableBuildCheck` (default false), because it can update and restart real servers.
   - `upload-sweep`: cleanupStaleUploads, every `polling.uploadSweepMs` (default 3600000 ms).
   - `scheduler`: tickScheduler, every 15 s (fixed).
   - `crash-watch`: checkServersOnce (crash recovery), every 5 s (fixed).
   - `panel-update-check`: checkForPanelUpdate, every 6 h (fixed). Gated by `updates.check` (default true).
   - `metrics`: sampleOnce, every `metrics.sampleSec` (default 30 s). Gated by `metrics.enabled` (default true).
   - `offsite-retry`: retryReplication, every 10 min.
   - `offsite-watch`: checkDestinations, every 30 min.
   - `tailscale-names`: tailscaleStatus({force: true}), every 5 min.
   - `disk-watch`: checkDisks, every 10 min.
   - `storage-scan`: rescan (storage walk), every `storage.scanIntervalMs` (default 3600000 ms).
   - Also at this point: a listener for finished backups (`onBackupFinished`, which replicates to off-site destinations), and one immediate `tailscaleStatus()` call whose errors are ignored.
9. `app.listen(PORT, HOST, callback)` opens the port. In the callback, in order:
   - Logs the listen address and data folder. If bound to all addresses, lists LAN URLs (`localAddresses`).
   - `process.send({type: "ready", port, host, shareUrls})` to the Electron supervisor (IPC; only present when forked).
   - `process.send({type: "startup-settings", openAtLogin, startHidden})`.
   - `pollServers()` (first poll now). If server stats are enabled, one `getServerResourceStats()` call. One `getSystemStats()` broadcast.
   - `cleanupStaleUploads()`.
   - `markHealthy()` (self-update health marker; a waiting update can stop waiting).
   - `resumeCommunityView()` (restarts the community view if it was on when the panel stopped).
   - After 15 s: `sweepWindowsOnBoot()` (re-attach or hide windows of servers already running).
   - After 12 s: `startAutoStartServers()` (servers set to start with the panel, after the first poll).
   - `sweepPartialBackups()`; `applyBotSettings()` (Discord bot); `startNotifier()`; `startAuditFeed()`; `tidyStoredAddresses()`.
   - If `updates.check`: after 60 s, `checkForPanelUpdate()`.
   - After 30 s: `checkDisks()`. After 90 s: `checkDestinations()`.
   - After 60 s: the first `rescan()` of storage (deferred because walking every game install is heavy).
   - `scheduleAll(getConfig())`: starts the timers registered in step 8.
10. `server.on("error")`: if the bind fails, logs `[FATAL]`, sends `{type: "bind-error", code, port}` to the supervisor, and exits with code 17.
11. `onConfigChange` listener (live config changes): `network.publicAddress` runs `tidyStoredAddresses()` then `pollServers()`. Any `polling.*` change runs `rescheduleAll()`. Any `startup.*` change re-sends the startup settings.
12. Shutdown. Triggered by IPC `{type: "shutdown"}` from the supervisor, or by SIGTERM or SIGINT. Steps: `stopAll()` (timers), `stopBot()`, `stopCommunityView()`, `killTrackedSteamCmd()` (kills in-flight SteamCMD installs, which are grandchildren that Windows would not clean up), then `server.close()` and `process.exit(0)`. A 5 s unref'd timer forces the exit. Game server processes are deliberately left running (index.js comment).
13. IPC `{type: "query-active-jobs"}` is answered with `{type: "active-jobs", jobs: hasActiveJobs()}`, so the supervisor can ask before a restart.
