---
tags: [inventory, s5]
---
# S5 install and update pipeline (Node.js GodlyPanel)

Scope: SteamCMD driver, server creation (jobs, ports, servers.json), game update, build tracker, auto-update, update history and rollback, Java/VC redist, the routes that drive them, tests, git fix history, external calls.

Read-only pass from code. Nothing executed. Paths under `src/server/` unless shown. Line numbers are `file:line`.

## Key findings

- SteamCMD is the only Steam install path. Creation and update each spawn `steamcmd` directly; the update path does NOT verify SteamCMD's verdict, creation does (`serverCreationService.js:416-435`).
- Creation runs in-process as a fire-and-forget job. State is polled over HTTP (`GET /api/servers/create/:jobId`). No SSE event, no cancel, no cleanup on failure.
- Update is a stop, backup, SteamCMD run (`validate`), then optional restart and health watch. The server lock is held via `serverOps.runDetached` for interactive requests and `runOperation` for the scheduler. The auto-update path bypasses the lock.
- `servers.json` is written only by `data/serverStore.js`, through `util/atomicJson.js` (temp file, fsync, `.bak`, rename) and a per-process write queue.
- No Java or VC++ redist provisioning exists in code. Java for Minecraft is either on PATH or fetched by a generated PowerShell script at first start. Terraria's XNA 4.0 MSI is the only prerequisite the panel downloads.

## 1. SteamCMD driver

### Location and install

| Item | Value | Ref |
|---|---|---|
| Managed path (default) | `<dataDir>/tools/steamcmd/steamcmd.exe` (Linux: `steamcmd.sh`) | `config/configStore.js:23-26`, `services/steamCmdProvisioner.js:94-101` |
| Config override | `config.paths.steamCmdPath` (blank = default) | `config/configSchema.js:36` |
| Download URL (Win) | `https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip` (pinned) | `platform/win32.js:56` |
| Download URL (Linux) | `https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz` (pinned) | `platform/linux.js:156` |
| Download check | HTTP ok; zip magic `PK` or gzip magic `1f 8b`; size >= 1024 bytes | `steamCmdProvisioner.js:14-18, 25, 37` |
| Extract | Win: `adm-zip` in-process, must contain exe name. Linux: system `tar -xzf` | `steamCmdProvisioner.js:21-41` |
| Self-bootstrap | runs `steamcmd +quit` once, output piped to job log, no timeout | `steamCmdProvisioner.js:59-66` |
| Dedup | `inFlight` promise shares concurrent installs | `steamCmdProvisioner.js:76-86` |
| Linux prereq | `missingSteamLibs()` returns a hint for 32-bit libs (message only) | `platform/linux.js:159-161` |
| Checksum / signature | none on the SteamCMD download (HTTPS + pinned URL only) | `steamCmdProvisioner.js:14` |
| Consent | create returns 409 `steamcmd-not-installed` until `acceptSteamCmdDownload: true`; settings can install explicitly | `serverCreationService.js:764-771`, `routes/settings.js:180-187` |

### Command line built

| Use | Argv (in order) | Ref |
|---|---|---|
| Create | `+force_install_dir <dir> +login anonymous [+app_set_config <app> mod <m>] +app_update <appId> [-beta <branch>] validate +quit` | `serverCreationService.js:353-364` |
| Update | `[+force_install_dir <installDir>] +login anonymous [+app_set_config ...] +app_update <appId> [-beta <branch>] validate +quit` | `updateService.js:181-191` |
| Build check | `+login anonymous +app_info_update 1 +app_info_print <appId> +quit` | `buildTracker.js:46-81` |
| Workshop (packs) | `+force_install_dir <dir> +login anonymous +workshop_download_item <app> <id> +quit` (also a vpk batch) | `games/packInstall.js` (run() at ~221-252) |
| Self-bootstrap | `+quit` | `steamCmdProvisioner.js:61` |

- `steamBranchArgs` (`util/steamBranch.js:2`): `-beta <name>` only if name matches `^[A-Za-z0-9._-]{1,40}$`. Invalid names are silently dropped (installs the public branch).
- `steamModArgs` (`util/steamBranch.js:6-9`): `+app_set_config <app> mod <name>` only for app id `\d{1,10}` and mod name pattern. Used by HL/DS-style apps (e.g. `games/hlds.toml` `update_mod = "cstrike"`).
- Login: anonymous only. No Steam account, no password, no 2FA handling anywhere in Node.

### Output parsing and verdict

- Create (`installWithRetries`, `serverCreationService.js:415-438`):
  - Success if log tail (last 64 KB, `tailOfFile` `:387-398`) matches `Success! App '<appId>' (fully installed|already up to date)` (case-insensitive).
  - Retry up to 3 attempts only on `Missing configuration` (SteamCMD exit 8 on fresh install).
  - Other failure: throw with last `^ERROR!` line, prefix stripped. Else "finished without confirming the install".
  - Exit code is logged only (`:420`), never trusted.
- Update (`updateService.js:198-267`): exit code is logged (restart path) or ignored. No success-line check, no retry. Outcome is recorded as `updated` regardless.
- Build check (`buildTracker.js:87-98`): parses `"branches"` -> `"public"` -> first `"buildid"`. Non-zero exit = error.
- No percent progress is parsed from SteamCMD output. SteamCMD stdout goes straight into the job log file.
- Log files: create `data/jobs/creation/<jobId>.log`; update `data/jobs/update/<name with non-alnum to _>-<epochMs>.log` (`updateService.js:172-179`).

### Timeouts

| Operation | Timeout | Ref |
|---|---|---|
| Create SteamCMD run | none | `serverCreationService.js:365` |
| Update SteamCMD run | none | `updateService.js:198` |
| Self-bootstrap | none | `steamCmdProvisioner.js:61` |
| Build check (app_info) | 5 min, then `child.kill()` | `buildTracker.js:44, 64-67` |
| Workshop vpk batch | 30 min | `games/packInstall.js` (run timeouts) |
| Workshop per item | 90 min | `games/packInstall.js` |
| Update waits for stop | 90 s, poll 2 s, then throws | `updateService.js:19-20, 86-98` |

### Per-game data

- Templates: JS `data/gameTemplates.js` (ark-asa `2430930` shared install, ark-ase `376030`, conan `443030`, valheim `896660`, enshrouded `2278520`, dragonwilds `4019830`, windrose `4129620`, subsistence `1362640`, 7days `294420`, palworld `2394010`, rust `258550`, zomboid `380870`, satisfactory `1690800`, vrising `1829350`, corekeeper `1963720`, sotf `2465200`, ...). Fields: `updateAppId`, `sharedInstall`, `updateBranch`, `updateMod`, `estimatedInstallBytes`.
- Packs: `games/*.toml`, 86 with `method = "process"` plus 1 `gamedig`. `[install]` gives `steam_app_id`, `store_app_id`, `branch`, `update_mod`, `shared`, `layout_root`. Mapped by `games/packTemplate.js:62-65, 149-154`.
- Branch: only `games/theisle.toml:15` (`branch = "evrima"`, app 412680).
- Mod: only `games/hlds.toml:15` (`update_mod = "cstrike"`, app 90).
- Beta password: none supported. `games/motortown.toml:4` says the install is expected to fail until the beta code is supported.
- Non-Steam installs: `zipInstall` (GitHub release, e.g. Terraria tModLoader), `webInstall` (Mojang jar, terraria.org zip). Both documented in section 4.

## 2. Server creation

### Routes

| Method | Path | Perm | Request | Response |
|---|---|---|---|---|
| GET | `/api/templates` | admin (`panelRoutes.js` `/api` admin mount) | none | list from `listTemplates()` (`api.js:557`): `{id, displayName, type, sharedInstall, fields, ports, implicitPorts, mapChoices, fieldMeta, requiresEula, sessionIsAddress, zipInstall, webInstall}` |
| GET | `/api/templates/:id/suggest` | admin | none | `{ports, sharedInstallDir, rconPassword, publicAddress, defaultInstallParent}`; 404 `{error}` on unknown (`api.js:564-571`) |
| POST | `/api/servers` | admin | `{templateId, name, ports..., installParent?, slug?, sessionName?, sessionLabel?, rconPassword?, eulaAccepted?, acceptSteamCmdDownload?, acceptZipDownload?, acceptWebDownload?, ...fields}` | 200 `{success, jobId}`; 400 `{error, code?}`; 409 `{error, code, details?}` for `steamcmd-not-installed`, `zip-download-not-accepted`, `web-download-not-accepted` (`api.js:574-587`) |
| GET | `/api/servers/create/:jobId` | admin | none | job object or 404 `{error:"Unknown job."}` (`api.js:589-596`) |
| POST | `/api/settings/steamcmd/install` | admin | none | `{success, path}`; 500 `{error}` (`routes/settings.js:180-187`) |
| GET | `/api/settings` | admin | none | includes `steamCmdInstalled` (`routes/settings.js:40`) |

### Flow (`serverCreationService.js:738-876`, `createServer`)

1. Reject line breaks/NUL in string params (`:744-748`) and object values (`:747`).
2. `suggestParams` then fill missing ports (`:750-753`).
3. `validateNewServer` (`:756`). See ports section.
4. Consent gates (`:764-814`): SteamCMD (if template uses it and not already installed; skipped when reusing a shared install); GitHub zip (lookup only, shows tag/size); web download (shows host, size, checksum kind, extras). EULA for Minecraft (`:816`).
5. `slug = slugify(slug || name)`: lowercase, `[^a-z0-9]+` to `-`, trim `-`, max 40 chars (`:113-119`, `:820`).
6. Install dir: `installParent || config.paths.serversRoot` + slug (`:826-833`). Folder checked by `inspectFolder` and `assertStorageHeadroom` (`:828-836`). Shared install reuses sibling's dir.
7. Job id `${slug}-${Date.now()}` (`:865`), registered in `jobs` Map and written to `data/jobs/creation/<id>.json` (`:867-868`). Then `runJob` fire-and-forget (`:871`). Returns jobId.

### runJob (`:445-733`) steps

1. Open log `data/jobs/creation/<id>.log` (`:448-450`); `markJobActive` (processRegistry, not serverOps) (`:452`).
2. Install branch (`:460-490`):
   - shared install: skip, log "Reusing".
   - `template.zipInstall` -> `installZipRelease` (`:470`).
   - `template.webInstall` -> `installWebDownload` (`:478`).
   - `template.updateAppId` -> `installWithRetries(dir, appId, ..., branch, mod)` (`:486-489`), status `installing`.
3. status `configuring` (`:492`). Params augmented with `steamCmdExe = config.paths.steamCmdPath`, `installLayoutRoot`, `startScriptFilename`.
4. Write start script (`:518-522`), inner `Start_Server.bat`, config file (`:530-542`), patch installed config (`:545-562`, e.g. Subsistence `UDKEngine.ini` created if missing), enable RCON by regex (`:564-584`), copy installed files never overwriting (`:586-599`), copy static assets (`:601-610`), extra files (`:612-618`).
5. `needsSteamCmd` (tModLoader Workshop mods) and `postWrite` (warnings) (`:626-633`).
6. Entry: `buildServerEntry(p)` (`:635`), session label, direct launch derived from script (`:644-652`), or pack launch with install steps (`:655-677`).
7. Folder marker `.godlypanel-server.json` in install dir, not for shared installs (`:681-683`).
8. `addServer(entry)` = `serverStore.add` (`:685`).
9. Optional first boot: `startServer`, 20 s wait, `stopServer`, 3 s, patch file (`:687-708`), status `first-boot`.
10. Status `done`, `serverName`, `warnings` (`:710-714`). `pollServers()` kicked (`:724`).
11. On any throw: status `error`, `error`, log `ERROR:` (`:726-728`). `finally` `markJobDone`, log end.
- No cleanup of partial install folder. Server not registered on failure.

### Job state model

- Object: `{jobId, status, template, name, logPath?, serverName?, warnings?, error?}`.
- Statuses seen: `queued` (create), `downloading`/`installing` (zip and web via `onStage`, `zipInstall.js:161,183`, `webInstall.js:269,292`), `installing` (SteamCMD `:487`), `configuring` (`:492`), `first-boot` (`:688`), `done`, `error`.
- No percent. Zip and web log progress every 10% in the log text only (`zipInstall.js:156-175`).
- Memory `jobs` Map (`:41`), persisted per change to `data/jobs/creation/<jobId>.json` (`saveJobState` `:44-56`, best effort, not awaited). `getJob` reads memory then disk (`:101-111`). Job id must match `/^[a-z0-9-]+-\d+$/` (`:99`).
- Done-job survives an API restart by disk file (`:36-40` comment).

### SSE events

- None for creation. The UI polls. Verified: no `broadcastSseEvent` call in `serverCreationService.js`.
- Adjacent events that a create/update causes: `server_update` (`pollingService.js:103-112`, admin full / guest sanitized), `server_operation` (`serverOps.js:62-64`, see section 3), `activity` with `update.*` types (`activityLog.js:41`), `server_removed` (`serverRemoval.js:173`).

### Port allocation and refusal

- Defaults (`config/configSchema.js:42-47`): game start 8000, step +3; RCON start 26000, step -1; `reservedPorts: []`.
- `suggestPorts` (`:222-245`): game run = game port + games's own companion/query offsets, consecutive block of `blockLayout(template).size`; RCON one at a time. Free test = in `taken` set (store, implied ports, ARK start scripts), in reserved list, or `portBusy(port)` probe (`util/portProbe.js`). Walk stops at 1024 or 65535. Null -> error "There is no free ... port".
- `portOwners` (`:161-211`): counts entry `port`/`queryPort`/`rconPort`, implied ports, and for `type == ark` the `-Port=`, `-QueryPort=`, `-RCONPort=` in start scripts (incl. shared-install `Start_*.bat`).
- `validateNewServer` (`:284-344`) refuses, in order:
  - name exact-duplicate (`:289`); name in `Object.prototype` (`:288`).
  - port not integer 1024..65535 (`:300`).
  - port == panel port (`:301`); port in reserved list (`:302`).
  - two own ports equal (`:306-312`).
  - game + offset (implied) beyond 65535 (`:322`); implied port equals another own port (`:323-330`); implied or entry port used by another server or by the template's precaution (`:330-343`).
- Implied rule: `portRules.js:9-12` every game keeps game+1 unless it declares offset 1. Query at `blockLayout` after held ports (`:32-38`). `firstSafePort` (`:24-26`).
- Note: `validateNewServer` runs before `addServer`, with no lock. Two concurrent creates can both pass (see gaps).

### servers.json

- File `data/servers.json` (`data/serverStore.js:16`), shape `{schemaVersion: 1, servers: [...]}`, tab-indented JSON.
- Only writer: `data/serverStore.js`. Functions: `add` (`:83`), `addMany` (`:102`, importer), `update(name, patch)` (`:124`, used by ports, tags, session label, RCON rotation, server addresses), `remove` (`:141`).
- Atomic write `util/atomicJson.js:9-26`: write `<file>.tmp`, fsync, copy old to `<file>.bak`, rename. `readJson strict` (`:35-56`) falls back to `.bak` on a damaged file, throws on lock errors.
- Serialization `createWriteQueue` (`:63-70`), per process only. App takes a single-instance lock on the data dir (per comment).
- Entries are frozen (`:23-28`). Change events to in-process listeners only (`:66-74`), not SSE.
- Entry fields written by `packTemplate.js:118-160` (and JS templates): `name, type, method, host:"127.0.0.1", port, queryPort?, sessionName?, serverPassword?, configPath(s)?, startScriptPath, workingDir, processName, steamCmdPath, installDir (trailing sep), updateAppId, autoUpdate:false, updateBranch?, updateMod?, windowMode?, launch{...}, stop{...}, sessionLabel?, rconPort, rconPassword` (JS templates). Store adds: `id` (uuid), `createdAt` (ISO), `source` ("created" | "imported").
- Other writers outside `serverStore`: none. Folder marker written by `serverRemoval.writeMarker` (`serverRemoval.js:110-115`) with `{name, createdAt, note}`.

## 3. Update flow

### Routes

| Method | Path | Perm | Body | Response |
|---|---|---|---|---|
| POST | `/api/control/:serverName/update` | `server.update` (`control.js:125-130`) | `{proceedWithoutBackup?}` (only literal `true` counts) | 200 `{success, message}` sent after stop, backup and spawn (`control.js:97-102`, `describeUpdate` `:111-121`). 409 `{error, code: server_busy}` or `{code: backup_failed}`; 500 otherwise |
| POST | `/api/control/:serverName/update-reboot` | `server.update` | same | same, starts servers afterwards (`control.js:103-108`) |
| GET | `/api/control/:serverName/update/status` | `server.update` (`control.js:180-188`) | none | `{history[<=5, newest first], latest, healthTimeoutMin, rollback:{available, reason, backupId}}` |
| POST | `/api/control/:serverName/update/rollback` | `server.update` (`control.js:193-204`) | `{restart?: true}` | 202 `{...}` via `runDetached`; 409 codes from `rollbackRefusal` (`no_update`, `already_rolled_back`, `no_backup`, `still_checking`) |
| POST | `/api/server/:serverName/auto-update` | admin (`api.js:99-112`) | `{enabled: bool}` | `{success, autoUpdateEnabled}`; 400 if no `updateAppId` |

### updateServer (`updateService.js:100-271`)

1. Refuse if no `updateAppId` (`:104`), or SteamCMD missing (`:111-116`, before anything stops).
2. Group = `getUpdateGroup` (`:77-84`): ARK shared installs = all servers with same `installDir`; else self.
3. `restartTargets` = `serversToRestart ?? group.filter(online)` (`:127-128`). `wereRunning` = online ones (`:130`).
4. Stop all online in group (`:132-134`). Wait up to 90 s (`:136-141`). On timeout: throw "Update aborted", servers left stopped (no restart).
5. Backup (`snapshotBeforeUpdate`, `updateSafety.js:29-58`): per server, `kind: "pre-update"`, `reason: "Before updating the game"`, `mode: "live"`. Skipped if `beforeUpdate` off (server choice wins over panel default `backups.beforeUpdate`, `beforeUpdateEnabled` `updateSafety.js:17-19`). Skipped quietly on `no_paths`/`nothing_to_back_up`. Other failure: if not `proceedWithoutBackup`, restart `wereRunning`, throw 409 `backup_failed`.
6. `fromBuilds` = `readInstalledBuild` per server (`:168-169`).
7. Spawn SteamCMD detached with stdio to update log (`:198-203`). `trackSteamCmd` pid.
8. `restart: true`: on `exit`, `recordUpdate` (history `checking`), start each target, `finish()`, `watchRestarted` (health watch in background). Non-zero exit is logged, restart happens anyway (`:234-238`).
9. `restart: false`: on `exit`, `recordUpdate` (history `updated`), `finish()`. `child.unref()`.
10. Returns `{groupNames, logPath, restart, finished, preUpdateBackupIds, backupSkipped}`.

### Interaction with the lock and intent

- Interactive: `control.js:97-108` wraps `updateServer` in `runDetached(name, "updating", ...)` (`serverOps.js:156-189`). Refuses at once with `BusyError` 409 `server_busy` if the server is busy. Lock held until `started.finished`.
- Scheduler: `scheduler.js:117-131` `runOperation(name, "updating", ..., {wait: true})` around `updateServer(server, {restart:true})` + `finished`.
- Auto-update: `autoUpdateService.js:122` calls `updateServer` directly, no lock. See gaps.
- Intent: `stopServer` records `stopped` (`serverControl.js:229`, not on rust-owned), `startServer` records `running` (`:84`). Crash watcher therefore leaves an update-stopped server alone; `update-reboot` sets `running` again.
- Cancel: `cancelOperation` (`serverOps.js:117-130`) only sets a flag, never stops SteamCMD.

### History and health

- `data/state/updates-history.json` (`paths.updateHistoryFile`), keyed by server name, newest 20 (`updateHistory.js:8-38`). Record: `{at, fromBuild, toBuild, branch, backupId, outcome, rolledBackAt?}`.
- Outcomes: `checking` (restart path, awaiting health), `updated` (plain update), `ok`, `failed`, `rolled_back`.
- `watchHealth` (`updateSafety.js:67-75`): polls `serverStatus[name].online` every 1 s until `gameUpdates.healthTimeoutMin` (default 10 min, `configSchema.js:107`). `watchRestarted` (`updateService.js:43-70`) sets `ok`/`failed` and writes activity `update.verified` or `update.failed`.
- `toBuild` read after SteamCMD ends (`readInstalledBuild`, `updateService.js:30`).

### Backup before update, rollback

- Backup is a save-folder backup (`backupService.createBackup`), not the game binaries.
- `rollbackRefusal` (`updateSafety.js:79-88`): no record, already rolled back, no `backupId`, or outcome `checking`.
- `rollbackUpdate` (`:94-111`): `restoreBackup(server, backupId, {safety: true, restart})`; server must be stopped (`rollbackState` `:114-123`). Result says game files were NOT rolled back (`binariesRolledBack: false`). Writes `rolled_back` and `rolledBackAt`.

### Build tracker and auto-update

- Installed build: `<installDir>/steamapps/appmanifest_<appId>.acf` `"buildid"` (`buildTracker.js:26-37`). Digits-only app id.
- Remote build: `checkForUpdates` (`:106-146`): per distinct `updateAppId` among servers with `steamCmdPath`, runs `app_info_print` (5 min timeout), parses branch `public` (`:87-98`). Compares to `data/state/build-versions.json` (`:7`). First sighting seeds the baseline (`:130-134`). Change = `{appId, oldBuildId, newBuildId}`. Not persisted until acted on (`markBuildIdSeen`, `:17-22`).
- Timer: `index.js` registers `build-check` at `polling.buildCheckMs` = 900000 (15 min), disabled by default (`polling.enableBuildCheck: false`, `configSchema.js:54, 58`).
- Opt-in per server: `isAutoUpdateEnabled` (`autoUpdateSettings.js`, default = server's `autoUpdate` field, `data/state/auto-update-settings.json`).
- Rollout (`autoUpdateService.js:72-135`): Discord alert via `sendUpdateAlert` (webhook, `discordService.js:99-107`), countdown steps 15/10/5 min with RCON broadcasts (`:13, 25-41, 93-109`), then "updating NOW", then `updateServer(rep, {restart:true})` per install group (`:116-128`). Message for ARK ASA app 2430930 says "All ASA servers" (`:48-53`). Failures caught and alerted (`:123-127`). `markBuildIdSeen` runs regardless (`:134`).

### Panel self-update

- `/api/updates/panel*` (`routes/updates.js`), `services/panelUpdate.js`, `selfUpdate.js`. Out of scope for this note except hosts (see section 7).

## 4. Java provisioning and VC redist (Windows)

- Node code has no Java detection, download, or install. Grep for `jdk`, `jabba`, `openjdk`, `adoptium`, `temurin` in `src/` finds only templates and comments.
- No VC++ redist code. Grep for `redist`, `vcredist`, `VC++`, `vcruntime` across `src/`, `electron/`, `packaging/`, `scripts/` finds nothing. Docs only:
  - `docs/GAME_SUPPORT.md:85`: Killing Floor 2 ships `Binaries\Redist\vcredist_x64.exe` in its install; the panel does not run it.
  - `docs/TROUBLESHOOTING.md:147`: Visual C++ 2012 x64 runtime mentioned as a failure cause.
- Minecraft vanilla (`games/minecraft-vanilla.toml`, Mojang jar via `[install.web]`): the Java it runs is whatever `java` is on PATH. The launch was not traced in full. `javaMajor` from Mojang's listing is returned by the resolver (`webResolvers.js:36`) but not consumed anywhere in `src/server`.
- Minecraft modpack (NeoForge, Fabric, Forge): `variables.txt` written with `RECOMMENDED_JAVA_VERSION=25`, `JDK_VENDOR=temurin`, `JABBA_INSTALL_URL_PS=https://github.com/Jabba-Team/jabba/raw/main/install.ps1`, `JABBA_INSTALL_VERSION=0.14.0` (`gameTemplates.js:101-117`).
  - Static assets `resources/templates/neoforge/install_java.ps1` and `start.ps1` copied to the server folder (`gameTemplates.js:959-966`).
  - At the script's first start, `install_java.ps1:43-66` asks the user, downloads jabba into `$HOME\.jabba`, runs `jabba install temurin@25`. This runs on the user's PC from the generated script, not from the panel.
- Terraria (tModLoader zip): Microsoft XNA Framework 4.0 redist MSI as a `webInstall` extra (`games/terraria-vanilla.toml:26-40`):
  - `download.microsoft.com`, pinned SHA-256 `47260420...`, 7054848 bytes, signer `Microsoft Corporation`.
  - Authenticode check via `powershell Get-AuthenticodeSignature` (`webInstall.js:49-51`).
  - Unpacked with `msiexec /a <msi> /qn TARGETDIR=<dir>` (admin image, not installed), 3 min timeout (`webInstall.js:34, 64`).
  - Files matching `pick` copied into `1458/Windows` (`webInstall.js:206-232`). Nothing installed on the PC.
- Consent: `acceptWebDownload` 409 lists extras with host, size, signer (`serverCreationService.js:804-807`).

## 5. HTTP routes and tests

### Tests covering this area

| File | Asserts (one line) |
|---|---|
| `tests/api/creation.test.js` | Conan/other games refuse query, RCON, duplicate ports; accept defaults; reach the SteamCMD consent 409 |
| `tests/api/creationJobs.test.js` | Refuses bad, reserved, panel ports; `__proto__`-style names; line breaks; non-text values; job id only for panel-made ids |
| `tests/api/portDefaults.test.js` | Default run goes after taken ports; longer run for games with more ports; negative step counts down |
| `tests/api/zipInstall.test.js` | 409 with what/from-where until agreed; ports checked first; full install on Windows (skipped elsewhere) |
| `tests/api/webInstall.test.js` | 409 lists maker, size, checksum, extras; no-checksum message; full install on Windows |
| `tests/api/servers.test.js` | Update refused up front when SteamCMD missing, before stopping; start refused when already running |
| `tests/api/updateSafety.test.js` | Pre-update backup on/off/null; failed backup gives 409 with no SteamCMD and restarts; `proceedWithoutBackup` only literal true; ARK siblings backed up; health ok/failed and feed; status 403 for guest; rollback restores saves, refuses while running, restart, no-backup, permission |
| `tests/api/ports.test.js` | Port edits: range, own duplicates, game+1 clash, panel port, ARK start-script ports |
| `tests/api/removal.test.js` | Created folder deleted with marker; marker of other server refused; shared install deletes only its own script |
| `tests/api/lifecycle.test.js` | Start/stop/restart states and lock; stop allowed while starting |
| `tests/api/handover.test.js` | Rust-owner only: game process survives daemon restart |
| `tests/unit/buildTracker.test.js` | `readInstalledBuild` only: manifest, missing, no buildid, bad app id. Remote check and `parsePublicBuildId` untested |
| `tests/unit/steamBranch.test.js` | `-beta` and `+app_set_config` arg filtering |
| `tests/unit/updateHistory.test.js` | Keeps newest 20; patch by time; trimmed record no-op; corrupt file reads empty; two servers finishing together lose nothing; proto names |
| `tests/unit/updateSafety.test.js` | Backup precedence (server over panel); `watchHealth` fail/ok/already online |
| `tests/unit/serverOps.test.js` | Refuse second job; queue for scheduled; release on throw; `runDetached` early answer |
| `tests/unit/portRules.test.js` | Precaution offset 1; first free run up/down; no template breaks the rule |
| `tests/unit/portProbe.test.js` | TCP and UDP listener detection; free port reads free |
| `tests/unit/downloadVerified.test.js` | sha256/sha512 match and mismatch delete; `maxBytes` cut-off |
| `tests/unit/zipInstall.test.js` | Exact asset name pick; GitHub-only hosts; digest only from `digest` field; spec checks |
| `tests/unit/webInstall.test.js` | Host allow-list; spec defaults; size cap; bad checksum refused; no-checksum download allowed |
| `tests/unit/packInstall.test.js` | `copy_if_missing` and `ini_set` install steps (not SteamCMD) |
| `tests/unit/packs.test.js` | Pack fixture with `branch = "evrima"` (line 164) |
| `tests/real/install-conan.mjs`, `ops-conan.mjs`, `games.mjs`, `conformance.mjs` | Real SteamCMD installs and ops; not part of unit runs |
| `tests/ui/create-every-game.mjs`, `create-zip-consent.mjs` | Browser create flows, consent dialogs |

Not covered by any test: `installWithRetries` success/retry logic (only the real harness); `checkForUpdates` and auto-update countdown; `ensureSteamCmd` download/extract; the Linux `tar` path.

### Routes list

- Creation routes: section 2 table.
- Update routes: section 3 table.
- Event stream: `GET /api/events` (`routes/dashboard.js:16-18`), any signed-in viewer, `addSseClient`.

### SSE events relevant here (`services/sseHub.js`)

| type | payload | audience | Ref |
|---|---|---|---|
| `server_operation` | `{type, serverName, operation: string\|null}` | all streams in this process (no filter) | `serverOps.js:62-64` |
| `server_update` | `{type, serverName, status}` (admin); guest gets sanitized status | admin / non-admin | `pollingService.js:103-112` |
| `backup_progress` | `{type, serverName, phase, detail}` | per-server permission | `backupService.js:247` |
| `server_removed` | `{type, serverName}` | all | `serverRemoval.js:173` |
| `activity` | `{type, event}`; `event.type` in `update.backup_failed`, `update.backup_skipped`, `update.verified`, `update.failed`, `update.rolled_back` | activity visibility | `activityLog.js:41`, `updateService.js:149,163,63-65`, `updateSafety.js:109` |

Limits: 32 clients, 15 s heartbeat, 1 MB buffered per client then cut (`sseHub.js`).

## 6. Quirks and fixes (from `git log -n 400 -- src/server`)

| Commit | Bug | Guard now |
|---|---|---|
| `2272507` | Conan "succeeded" in 15 s with no game: empty `steamapps` counted as success; first-run `Missing configuration` (exit 8) | Success judged by SteamCMD's closing line; `Missing configuration` retried up to 3 times; other errors fail with SteamCMD's `ERROR!` line (`serverCreationService.js:416-435`) |
| `4ceaebf` | Recorded `steamCmdPath` pointed at a file nothing created; first update failed. SteamCMD downloaded silently on Create | Entries record the path used (`:500`); `resolveSteamCmdFor` falls back to managed copy (`steamCmdProvisioner.js:94-97`); consent 409 before download (`:764-771`) |
| `ca2d2d9` | Conan game+1 raw UDP socket collided with query port; form let it through | Implied ports declared per template; refusal in `validateNewServer` (`:317-343`); `portRules.js` precaution offset 1 |
| `b961bf5` | ARK ASE and 7 Days kept ports silently | Reserved ports; ARK start scripts scanned (`portOwners` `:178-186, 194-208`); create disabled on clash |
| `b7e7f42` | Install root wrong for ARK ASE, Windrose, Subsistence | `installLayoutRoot` per template (`:507`, `:535-537`) |
| `28473e5` | Subsistence batch file did not `cd` to its folder; game ignored command-line ports | `cd /d "%~dp0"` in generated bat; `UDKEngine.ini` created with ports (`:544-562`); guard test fails any template that launches a sibling batch without changing folder |
| `9389f05` | Introduced branch choice and web installs | `steamBranchArgs` regex (`util/steamBranch.js:2`) |
| `2f35b1a`, `246e5ab` | Update history, health check, rollback added | `updateHistory` 20-record cap; `rollbackRefusal` guards (`updateSafety.js:79-88`); `checking` blocks rollback |
| `481c233` | Failed control action lost its error code | `code` included in control responses (`control.js:146-149`) |
| `2d97707`, `5317ffd`, `1e96a24` | Real-install verification for individual games (PZ, Rust, SCUM) | `tests/real` harness |

## 7. External dependencies and endpoints

### Programs shelled out

| Program | Used for | Ref |
|---|---|---|
| `steamcmd.exe` / `steamcmd.sh` | install, update, build check, self-bootstrap, Workshop | `serverCreationService.js:365`, `updateService.js:198`, `buildTracker.js:49`, `steamCmdProvisioner.js:61`, `games/packInstall.js` |
| `tar -xzf` (Linux) | SteamCMD tgz | `steamCmdProvisioner.js:29` |
| `msiexec /a` | unpack MSI extras | `webInstall.js:64` |
| `powershell -Command Get-AuthenticodeSignature` | verify MSI signer | `webInstall.js:49-51` |
| `adm-zip` (in-process) | SteamCMD zip (Win) and zip installs | `steamCmdProvisioner.js:5, 38-40`, `zipInstall.js` |

### Network endpoints

| Host / URL | Used by | Ref |
|---|---|---|
| `steamcdn-a.akamaihd.net` (SteamCMD zip / tgz) | SteamCMD download, pinned, no checksum | `platform/win32.js:56`, `platform/linux.js:156` |
| Steam CM network (via steamcmd, anonymous) | install, update, app info, Workshop | steamcmd runs |
| `api.github.com/repos/<repo>/releases/latest` | zip install lookup (e.g. tModLoader) | `zipInstall.js:22, 92-119` |
| `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com` | zip download (HTTPS, GitHub hosts only) | `zipInstall.js:21` |
| `piston-meta.mojang.com/mc/game/version_manifest_v2.json`, entry URL | Minecraft server jar lookup | `webResolvers.js:7, 24-37` |
| `piston-data.mojang.com`, `launchermeta.mojang.com` | Minecraft jar (allowed hosts) | `webResolvers.js:40` |
| `terraria.org/api/download/pc-dedicated-server/terraria-server-<ver>.zip` | Terraria server zip (HEAD then GET) | `webResolvers.js:49-58` |
| `download.microsoft.com/.../xnafx40_redist.msi` | XNA 4.0 MSI extra | `games/terraria-vanilla.toml:31` |
| Discord webhook (user-set URL) | update alerts | `discordService.js:99-107` |
| `github.com/Jabba-Team/jabba/raw/main/install.ps1` | Java via jabba, run by generated script on the user's PC, not by Node | `gameTemplates.js:117`, `install_java.ps1:43-66` |
| Local RCON / telnet to game servers | countdown broadcasts | `autoUpdateService.js:25-41` |

Out of scope here: mod sources (Modrinth, CurseForge, Thunderstore, GitHub, Workshop), cloudflared, panel self-update endpoints, Steam store art.

## Gaps and risks for a Rust port

- Auto-update runs `updateServer` without `runOperation`, so it can overlap a backup, restart or restore on the same server (`autoUpdateService.js:122` vs `scheduler.js:117-131`).
- Auto-update marks the build as seen even when the rollout failed, so a failed update is not retried until the next build (`autoUpdateService.js:123-134`).
- Build check reads branch `public` only and keys state by app id alone (`buildTracker.js:87-98, 129`). A beta-branch server (The Isle, `evrima`) is compared to the wrong build; two servers with one app id but different branches would share a baseline.
- Update does not verify SteamCMD's result: exit code only, no `Success!` line check, no `Missing configuration` retry (`updateService.js:224-267`). A failed `validate` is recorded as `updated`. Creation is stricter, so the two paths disagree.
- Update stop timeout (90 s) throws with servers left stopped and no restart (`updateService.js:136-141`); the backup-failure path does restart them (`:151-157`).
- SteamCMD download has no checksum or signature, unlike zip and web installs (`steamCmdProvisioner.js:14-18, 51`). Its self-bootstrap run has no timeout (`:60-66`), and neither do create and update SteamCMD runs (`serverCreationService.js:365`, `updateService.js:198`).
- Creation has no cancel, no partial-folder cleanup on failure, and no lock. Two creates with the same name or ports can pass `validateNewServer` before either calls `addServer` (`serverCreationService.js:284-344, 685`).
- Invalid `branch` values are silently dropped and the public branch is installed instead (`util/steamBranch.js:2`). Beta-password branches are unsupported (`games/motortown.toml:4`).
- No percent progress is parsed from SteamCMD output; the UI gets only status words and log text. A Rust port should decide whether to parse `progress: NN.NN` from SteamCMD.
