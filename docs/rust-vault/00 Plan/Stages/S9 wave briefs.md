---
tags: [stage, rust, s9, briefs]
---
# S9 wave briefs (shared rules, then one block per agent)

Repo C:\GodlyPanel, Rust workspace C:\GodlyPanel\rust, Node source C:\GodlyPanel\src\server, tests C:\GodlyPanel\tests\api. Read first: [[ADR-017 Panel ownership and cutover]], [[ADR-011 S3 route ownership]] and, as the pattern to copy, one finished area: `rust/crates/gp-api/src/ops_routes/schedules.rs` (route module over a host, `Caller`, `error_response`, `json_response`, `gate`) and `ops_routes/host.rs`. The Node code and the Node tests are the spec.

## Rules for every agent
1. You own ONLY: `rust/crates/gp-api/src/panel/<area>.rs` (replace it by a folder `panel/<area>/mod.rs` if it grows) and any NEW crate `rust/crates/gp-<name>` you make (add it to nothing but its own Cargo.toml; add it to `gp-api/Cargo.toml` `[dependencies]` as a path dependency: re-read that file right before editing and only append lines). Another agent works in the same workspace at the same time: never edit another area's file, `panel/mod.rs`, `router.rs`, `godlyd`, the root `Cargo.toml`, `Cargo.lock` by hand, other existing crates' sources (if you need a change in one, make it a tiny additive change and say so in your report), or anything under `src/server`, `tests/` (except new test files named `tests/api/<yourarea>-*.test.js` if you need more cases). Do not git commit. "Blocking waiting for file lock" from cargo is normal; wait. A half-written file of another agent can break the build for a moment: wait and retry.
2. Quality gate from C:\GodlyPanel\rust (Git Bash: `export PATH="$HOME/.cargo/bin:$PATH"` first; your own `CARGO_TARGET_DIR` as named in your block): `cargo fmt -p <crate>`, `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo test -p <crate>`, and `cargo check -p <crate> --no-default-features --target x86_64-unknown-linux-gnu --all-targets` for crates with OS-specific code. No `unwrap`/`expect` outside tests (tests: `#![allow(clippy::unwrap_used, clippy::expect_used)]`), no `unsafe`, edition 2021, short plain comments (what and why, no history). No Python here. Never log or print secrets, tokens, passwords or webhook URLs.
3. **Behaviour is Node's, exactly**: route paths and methods, status codes, JSON field names and order, error messages and `code` values, permission names, limits, defaults, audit lines (`admin.action` etc., worded as Node's `auditTrail` does). Where Node has an evident bug, keep Node's behaviour and list it in your report.
4. **Run the Node API tests of your area with no Node**: from C:\GodlyPanel, build the daemon first (`cd rust && cargo build -p godlyd`, with YOUR target dir it lands there: set `GP_GODLYD=<your target>/debug/godlyd.exe`), then `GP_TARGET=rust GP_PROCESS_OWNER=rust GP_CONTENT_OWNER=rust GP_OPS_OWNER=rust GP_INTEGRATIONS_OWNER=rust GP_PANEL_OWNER=rust node --test --test-timeout=120000 tests/api/<file>.test.js` (find your files with `grep -l "<route fragment>" tests/api/*.test.js`). Tests that need another area's routes may fail until that area lands: separate those from real failures in your report. Run only your files, never the whole suite, and never `taskkill` by image name (kill by PID only).
5. Also write Rust tests for the logic (examples from the Node unit tests in `tests/unit/` and the API tests, plus edge cases) and for the routes (look at how `ops_routes/*` tests build the router over a temp data dir).
6. Where Node reads or writes a file in the data folder, use the same file, same schema, atomic writes (`gp_store`), unknown fields preserved. Where Node calls another Node service that Rust already has (process engine, content, ops, integrations), use `host.process`, `host.content`, `host.ops`, `host.integrations` directly.
7. Anything Node does on a timer or at start-up for your area goes in `start(host)`. Do not use `GP_UPSTREAM` or call a Node app anywhere: none exists.
8. Reply with 10 lines max: files made, route count done of your list, test counts (Rust and Node-less API), gate results, deviations from Node, what is not done and why.

## Route assignment (from a probe of `godlyd` with all four owners on: these 142 still reached Node)
### status (11)
- GET /api/activity
- GET /api/activity/export
- GET /api/activity/search
- GET /api/my-servers
- GET /api/operations
- GET /api/platform
- GET /api/ports
- GET /api/server-stats
- GET /api/status
- GET /api/status/latest
- GET /api/system-stats

### look (13)
- GET /api/appearance
- PUT /api/appearance/:type
- DELETE /api/appearance/:type/image
- POST /api/appearance/:type/image
- POST /api/appearance/:type/refetch
- GET /api/appearance/:type/steam-candidates
- GET /api/art/:type
- GET /api/presets
- DELETE /api/presets/:id
- POST /api/server/:serverName/presets
- POST /api/server/:serverName/presets/:id/apply
- GET /api/templates
- GET /api/templates/:id/suggest

### accounts (19)
- GET /api/auth/join
- POST /api/auth/join
- GET /api/roles
- POST /api/roles
- DELETE /api/roles/:id
- PUT /api/roles/:id
- POST /api/setup/admin
- POST /api/setup/check-folder
- GET /api/setup/folder-defaults
- GET /api/users
- POST /api/users
- DELETE /api/users/:id
- PUT /api/users/:id/disabled
- PUT /api/users/:id/password
- PUT /api/users/:id/role
- PUT /api/users/:id/server-roles
- PUT /api/users/:id/servers
- GET /api/users/invite
- PUT /api/users/invite

### servers (26)
- GET /api/batch-files/by-server/:serverName
- POST /api/batch-files/by-server/:serverName
- GET /api/config/:serverName
- POST /api/config/:serverName
- POST /api/control/:serverName/:action
- POST /api/control/:serverName/update/rollback
- GET /api/control/:serverName/update/status
- DELETE /api/server/:serverName
- GET /api/server/:serverName
- GET /api/server/:serverName/checklist
- GET /api/server/:serverName/history
- GET /api/server/:serverName/history/:key
- GET /api/server/:serverName/history/:key/:id
- POST /api/server/:serverName/history/:key/:id/restore
- PUT /api/server/:serverName/launch
- POST /api/server/:serverName/launch/capture
- POST /api/server/:serverName/launch/detect
- GET /api/server/:serverName/log
- GET /api/server/:serverName/motd
- PUT /api/server/:serverName/motd
- GET /api/server/:serverName/options
- PUT /api/server/:serverName/options
- GET /api/server/:serverName/overview
- GET /api/server/:serverName/removal
- PUT /api/server/:serverName/session
- PUT /api/server/:serverName/tags

### jobs (16)
- GET /api/clone-jobs/:id
- GET /api/export-jobs/:id
- GET /api/export-jobs/:id/download
- POST /api/import
- POST /api/import/plan
- GET /api/import-jobs/:id
- POST /api/server/:serverName/clone
- POST /api/server/:serverName/export
- GET /api/server/:serverName/mods/client-pack
- GET /api/server/:serverName/mods/manifest
- POST /api/server/:serverName/mods/script-id
- GET /api/server/:serverName/mods/share
- PUT /api/server/:serverName/mods/share
- POST /api/server/:serverName/mods/share/rotate
- GET /api/servers/create/:jobId
- POST /api/uploads/modpack

### community (18)
- GET /api/community
- PUT /api/community
- POST /api/community/cloudflared/install
- POST /api/community/disable
- POST /api/community/enable
- GET /api/appearance
- GET /api/art/:type
- GET /api/auth/join
- POST /api/auth/join
- GET /api/operations
- GET /api/pack/:token/manifest.json
- GET /api/pack/:token/mod-list.txt
- GET /api/pack/:token/mod-pack.mrpack
- GET /api/pack/:token/mod-pack.zip
- GET /api/server-stats
- GET /api/status
- GET /api/status/latest
- GET /api/system-stats

### players (19)
- GET /api/server/:serverName/network
- POST /api/server/:serverName/network/firewall-rule
- GET /api/server/:serverName/player-admin
- POST /api/server/:serverName/player-lists/:list
- DELETE /api/server/:serverName/player-lists/:list/:player
- PUT /api/server/:serverName/player-lists/admins/:player/level
- GET /api/server/:serverName/player-stats
- GET /api/server/:serverName/players
- POST /api/server/:serverName/players/ban
- POST /api/server/:serverName/players/kick
- POST /api/server/:serverName/players/unban
- GET /api/server/:serverName/ports
- PUT /api/server/:serverName/ports
- POST /api/server/:serverName/ports/check
- POST /api/server/:serverName/rcon-password/rotate
- GET /api/server/:serverName/rcon-password/rotation
- GET /api/server/:serverName/window
- PUT /api/server/:serverName/window-mode
- POST /api/server/:serverName/windows/:action(hide\|show)

### settings (15)
- GET /api/settings
- PUT /api/settings
- GET /api/settings/access
- POST /api/settings/check-folder
- GET /api/settings/checklist
- GET /api/settings/discord-bot
- POST /api/settings/import/legacy
- POST /api/settings/import/legacy/preview
- POST /api/settings/import/scan
- POST /api/settings/notifications/test
- PUT /api/settings/secrets
- GET /api/settings/server-locations
- GET /api/settings/servers
- DELETE /api/settings/servers/:name
- POST /api/settings/steamcmd/install

### updates (5)
- GET /api/updates/panel
- POST /api/updates/panel/check
- POST /api/updates/panel/download
- POST /api/updates/panel/install
- POST /api/updates/panel/update-result/dismiss


`GET /api/ports` (global overview) belongs to **players**, not status. The community-listener copies of `appearance`, `art`, `operations`, `server-stats`, `status`, `status/latest`, `system-stats` and `auth/join` are answered by the **community** agent (wave 3) using what the earlier areas expose; the panel versions are the earlier areas' job.

## Wave 1 (three agents: accounts, settings, look)

### Agent 9A: `panel/accounts` (target dir `C:/gp-target-9a`)
Routes: the **accounts** list. Node: `routes/{users,roles,setup,auth}.js` (join part only), `data/{userStore,roleStore}.js`, `services/communityInvite.js`, `middleware/permissions.js` (the permission catalog and `requirePermission`), `util/passwordRules.js`, `services/auditTrail.js` (the `admin.action` wording). Rust has `gp-auth` (`UserStore`, `AppState::users_mut`, `roles()` read-only `RoleFile`): extend those crates additively for what is missing (user create/update/delete with `sessionVersion` bumps, the last-admin guard, per-server roles and server list validation, custom role create/update/delete with `roles.json` writes, the invite store and invite codes as Node keeps them). First run: `POST /api/setup/admin` creates the first admin and signs them in (the S3 post-proxy sign-in logic now happens inline); `setup/check-folder` and `folder-defaults` (Node `folderCheck.js`; keep it as `pub fn check_folder` other areas can call). `auth/join` (GET info, POST create account from an invite): put the logic in `pub` functions (`panel::accounts::join_info`, `join_create`) because the community listener (wave 3) calls them. Tests: `grep -l` for `/api/users`, `/api/roles`, `/api/setup`, `/api/auth/join`, `invite` in `tests/api`: roles, roleRoutes, setup, scopedAccess, communityInvite*, auth, passwordChange, visibility, sessions.

### Agent 9B: `panel/settings` (target dir `C:/gp-target-9b`)
Routes: the **settings** list. Node: `routes/settings.js`, `config/{configStore,secretsStore}.js`, `services/{setupChecklist,folderCheck,legacyImport,webInstall (the steamcmd install),discordService,storageService (only what settings.js calls)}.js`. The daemon already reads `config.json` and `secrets.json` per call; you add the **writers** with Node's validation (every field rule and error message in `configStore.js`), secrets patching (never echo secrets; PUT /secrets answers what Node answers), and after a change call `host.integrations.apply()` (and refresh anything in `host.ops` that caches config) the way Node's route triggers the forwarding. Server locations, legacy import and scan: port with `gp-fs` safe paths. `settings/servers` and its delete: use `host.content` (ADR-013) for the servers store. `GET /settings/checklist`, `notifications/test` and `discord-bot`: `host.integrations` already has the test send and the bot state (see `integrations/internal.rs`, `host.rs`); wire them (the desktop part of the test result: report what Node reported when it had no desktop parent). `steamcmd/install`: reuse `gp-install`'s SteamCMD pieces (S5). Tests: serverLocations, secretsLocation, discordAddress, discordBot, publicAddress, autostart, `grep -l "/api/settings"`.

### Agent 9C: `panel/look` (target dir `C:/gp-target-9c`)
Routes: the **look** list (appearance, art, templates, presets). Node: `routes/{appearance,art}.js`, `routes/api.js` lines ~444-476 and ~562-578 (presets, templates), `services/{artService,presetService}.js`, `data/appearanceStore.js`, and wherever templates come from (`gp-games`). Images: same size limits, mime sniffing and file names under the data folder, Steam art candidates and refetch through `gp-net` (SSRF-safe client, allowed hosts as Node). Presets: `presets.json`; apply merges into the server's options through `host.content`. `GET /api/art/:type` serves a stored image with Node's cache headers. Tests: appearance, `grep -l "/api/presets\|/api/templates\|/api/art"`.

## Wave 2 (three agents: status, servers, players): after wave 1 is reviewed

### Agent 9D: `panel/status` (target dir `C:/gp-target-9d`)
Routes: the **status** list. Node: `routes/dashboard.js`, the status/activity/operations/my-servers/platform handlers (`grep` in `routes/operations.js`, `routes/api.js`, `app.js`), `services/{pollingService,serverResourceStats,buildTracker,activityLog,metrics (only what status reads)}.js`, `platform/index.js` (`describePlatform`). The polling loop (`start`) computes each server's status (the Rust engine already knows run state: use it; keep the probing rules Node applies for ports, query and RCON that the engine lacks, via `gp-protocols`), caches the latest result, publishes the same SSE events (`docs/contract/sse-events.md`; the hub is `gp-api/src/hub.rs`), writes the same state files, and exposes a `pub struct StatusCache` through `host.provide` for the players and community areas. Build/version checks (`enableBuildCheck`), server stats (`enableServerStats`), system stats (CPU, RAM, disk). Activity: list, search and export reading `state/activity.jsonl` (the audit log writer exists in `gp-api::audit`). Tests: activitySearch, auditTrail, hang, golden (`tests/api/golden.test.js` replays 53 recorded requests: it must pass Node-less), `grep -l "/api/status\|/api/operations\|/api/system-stats"`.

### Agent 9E: `panel/servers` (target dir `C:/gp-target-9e`)
Routes: the **servers** list. Node: `routes/{api,control,batchFiles}.js` (the handlers listed), `services/{serverControl,perServerConfig,configHistory,motdService,serverRemoval,setupChecklist (the per-server one),logService (server log only),serverOps,windowlessLauncher (launch detect and capture),batchLaunch}.js`, `data/{serverIntent,serverOptions}.js`. Control actions go to the Rust engine (`host.process`) exactly as Node's `serverControl` did through `processClient`; update status and rollback through `host.content` (S5 update pipeline). Per-server config files (`config/:name` GET and POST, BOM handling, shared ARK configs, config history) use `gp-games` field definitions and `gp-fs`. Tests: servers, manage, lifecycle, launchOptions, history, motd, removal, tags, valheimConfig, asaSeparateConfigs, sharedSaves, configBom, recovery*, consoleScope, foreignProcess, handover.

### Agent 9F: `panel/players` (target dir `C:/gp-target-9f`)
Routes: the **players** list plus `GET /api/ports`. Node: `routes/{api (ports),serverWindowRoutes}.js`, `services/{playerAdmin,playerTracker,serverPorts,firewallCheck,rconRotation,rconClient,serverWindows,commandScope}.js`. RCON and query protocols exist in `gp-protocols`; firewall rule creation is Windows-only (`netsh`, through `gp-platform`; refuse with Node's message elsewhere); window show, hide and mode are Windows-only likewise. The tracker is a background task in `start` (join and leave detection from the engine's status and the status cache if present; read the Node tracker for its exact inputs; if the status area has not landed, define the small trait you need and say so). Tests: playerAdmin, network, ports, portDefaults, rconRotation, minecraftOps.

## Wave 3 (three agents: jobs, community, updates): after wave 2

### Agent 9G: `panel/jobs` (target dir `C:/gp-target-9g`)
Routes: the **jobs** list. Node: `services/{cloneService,exportJobs,serverBundle,importService,importJobs,bundleImport,modpackService,clientPack,modLock,serverCreationService (the job-polling route only; creation itself is S5)}.js`, `routes/{api,mods}.js` handlers listed. `gp-bundle` exists: reuse it. Uploads (`/api/uploads/modpack`, 500 MB, multipart): stream to a temp file under the data folder, same limits and messages, same cleanup of stale uploads. Tests: exportBundle, importBundle, creation, creationJobs, uploadsAndLimits, mods, webInstall, zipInstall.

### Agent 9H: `panel/community` (target dir `C:/gp-target-9h`)
Routes: the **community** list, including the separate listener's 13 routes. Node: `routes/{community,communityPack}.js`, `services/{communityListener,communityView,cloudflared,communityInvite (the store is 9A's: call its functions)}.js`; the listener is its own HTTP server on its own port with its own security headers, rate limits and the read-only subset described in `communityListener.js`, sharing the panel's sessions for staff when the owner allows it. Cloudflared install, run and stop (a managed child process through `gp-platform` and `gp-process` helpers: Windows and Linux downloads, same checks as Node; test with `tests/helpers/fakeCloudflared.js`). Tailscale: see what `gp-api` already has (`grep -ri tailscale`). Tests: communityListenerLimits, communityPack, communityView, communityInvite*, publicAddress.

### Agent 9I: `panel/updates` (target dir `C:/gp-target-9i`)
Routes: the **updates** list. Node: `routes/updates.js`, `services/{panelUpdate,selfUpdate}.js`, `src/shared/updateKey.js`, `scripts/{sign-update,release-manifest}.mjs`; Rust: `gp-update` has manifest verify and request validation; port the rest here: release check (whatever Node calls; honour the `GHP_UPDATE_*` test overrides Node has), download with progress and resume rules, hash and signature verification, **zip-level unpack and check** (`unpackAndCheck`, the part S8 left in Node: zip-slip, size and count caps, required files), the state in `state/panel-update.json`, the update-result file the helper writes, and the hand-over: a `shell_channel` module in `gp-api` that speaks ADR-016's stdio channel from the daemon's side (`@@gp ` lines on stdout, JSON lines on stdin; mirror `src/server/services/shellChannel.js`; `GHP_SHELL_IPC=stdio`), sending `apply-update` and handling `update-refused`. The desktop `notify` goes through the same channel, replacing Node's `process.send`. Tests: panelUpdate, panelUpdateTrust, selfUpdate, signedUpdates, updateSafety.
