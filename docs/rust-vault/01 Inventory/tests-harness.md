# Tests harness inventory

Scope: C:\GodlyPanel (read-only). Branch `close-hung-server-on-start`. LOC from `wc -l`. Line refs are `file:line`. Anything not read is marked UNKNOWN.

## 1. Helpers (tests/helpers)

| File | LOC | Purpose | Starts / stops | Windows-specific | Needed on Linux |
|---|---|---|---|---|---|
| instance.js | 279 | Boots the real panel as a child process in a temp data dir on a free port. `Api` cookie HTTP client; `until`, `freePort`, `tempDir`, `removeDir`, `serverEntry`, `runStandIn`, `stopStandIns` | `startInstance()` spawns `node src/server/index.js` (`:181`); `stop()` kills the child, sweeps its processes, removes the dir (`:224-240`) | `runStandIn` copies node as a named `.exe` (via fakeGame) | Nothing extra; imports winEmulation first (`:2`) |
| inprocess.js | 143 | Same shape as startInstance, but uses the Express app in the test process via supertest: `startInProcess()` (`:89`) imports `src/server/paths.js` and `src/server/app.js` (`:110`, `:118`) | `stop()` sweeps and removes the folder; no child process | none | Nothing extra |
| fakeGame.js | 209 | Stand-in game server: a copy of node (Windows) or a symlink to node (Linux), named like a game `.exe`, running a script that answers RCON, saves, logs, crashes on command. Exports `makeFakeGame`, `copyNodeAs` (`:94`), `copyNodeWithoutConsole` (`:156`), `killFakeGames`, `sweepProcessesUnder` (`:174`), `gameLog` | Started by makeFakeGame / runStandIn; killed by sweep (`:174-200`) | `.exe` image names; PE subsystem byte flip (`copyNodeWithoutConsole`); off Windows the sweep uses `pidsUnder` from winshim/procs.mjs (`:175`); `:188` names `powershell` | Symlink support (fs.symlinkSync) and /proc for process listing |
| winEmulation.js | 32 | Exports `onWindows` and `windowsOnly(reason)` (skip option). Off Windows and without `GP_WINSHIM_ON`, prepends `tests/helpers/winshim/bin` to PATH and sets `ComSpec`, `SystemRoot`, `USERPROFILE` | none | The whole file exists to fake Windows (PATH, ComSpec, SystemRoot) | Works as-is on Linux (it is the Linux shim) |
| winshim/winshim.mjs | 261 | Node stand-ins for tasklist, taskkill, cmd, powershell, tar, robocopy. Each answers only the exact forms the panel calls; anything else dies loudly | One process per tool invocation | Emulates Windows CLI syntax (`/FI`, `/FO CSV`, `-File`, `-Command`, Win32_Process CIM queries) | Node 22 |
| winshim/procs.mjs | 74 | Reads `/proc` to list processes in tasklist shape; `pidsUnder(folder)`, `treeOf(pid)` | none | Reproduces Windows image names from argv[0] | Linux `/proc` |
| winshim/bin/{cmd,powershell,powershell.exe,robocopy,taskkill,tasklist} | 2 each (12 total) | POSIX sh wrappers that exec `node winshim.mjs <tool>`; honour `GP_WINSHIM_NODE` | none | Names mimic Windows executables | POSIX sh |
| winshim/SystemRoot/System32/tar.exe | UNKNOWN (not read; `ls` shows 87 bytes) | Stand-in for Windows tar.exe at the SystemRoot path the panel uses | none | Named `.exe` | UNKNOWN content; verify before porting |
| fakeCloudflared.js | 32 | Stand-in cloudflared: prints quick-tunnel lines, stays up until SIGTERM or 10 min. Used via `GHP_CLOUDFLARED_EXE` (node) and `GHP_CLOUDFLARED_PREARGS` | Stays alive until stopped; self-exits after 10 min | none | Node 22 |
| fakeDiscord.js | 164 | Stand-in Discord gateway (hand-written WebSocket server) and web API (`/api/v10/applications/.../commands`, interaction callbacks), via `startFakeDiscord` (`:47`) | Runs an http server; its stop method is UNKNOWN (not read past line 164) | none | Node 22 |
| fakeS3.js | 135 | In-memory S3-compatible server that verifies AWS SigV4 signatures and payload hashes. `startFakeS3` (`:18`); `objects`, `requests`, `failNext(n)` | Runs an http server | none | Node 22 |
| fc.js | 25 | fast-check wrapper `check(property)`: fixed seed 20261005 unless `FC_SEED`; run count from `FC_RUNS` (default 200) | none | none | fast-check (devDependency) |
| images.js | 48 | `makePng`, `makeJpeg`: minimal valid image bytes built in memory | none | none | zlib |
| recoveryFixture.js | 45 | `bootRecovery(games)`: one `startInstance` per crash-recovery file, short recovery timings, one fake game per entry; `online`, `events`, `idle`, `stop` helpers | Via startInstance | none directly (uses fakeGame) | Same as startInstance |

Helper LOC totals: 1,447 for the js/mjs files listed above (sum of the LOC column, excluding the 12 LOC of bin wrappers and the UNKNOWN tar.exe).

How helpers start and stop things:
- Each panel child is killed in `stop()` (instance.js:224-240), then `sweepProcessesUnder(dir)` kills any stand-in game started from that folder (fakeGame.js:174), then the folder is removed.
- Stand-in games are created by `makeFakeGame` (fakeGame.js:108, copies or links node under a game-like name) or `runStandIn` (instance.js, copies node and spawns it with `setInterval`), and stopped by `stopStandIns()` or the sweep.

## 2. How tests/api start the server

Default mechanism (instance.js, used by the 30 spawn files and the 3 recovery files):
- `startInstance()` creates a temp dir, picks a free port (`freePort`, `:165`), and writes `servers.json` and `config.json` with `http.port` (`:169-177`).
- Spawns the real panel as a child process: `spawn(process.execPath, [path.join(ROOT, "src", "server", "index.js")], { env: { GHP_DATA_DIR: dir, GHP_PORT: port, GHP_RESOURCE_ROOT: resources, ... } })` (`:181-190`). Base URL is hard-coded as `http://127.0.0.1:${port}` (`:194`).
- Waits for readiness by polling `GET /api/setup/status` up to 80 times at 250 ms (`:198-204`).
- Creates the admin and guest accounts via `POST /api/setup/admin` and `/api/users` (`:210-214`).

Alternate mechanism (inprocess.js, used by the 39 inproc files; no child process):
- `startInProcess()` sets `process.env.GHP_DATA_DIR` in the test process (`:104`), imports `src/server/paths.js` to verify the folder (`:110`), then imports `src/server/app.js` and calls `createApp` (`:118`). Requests go through supertest, not a port.

Pointing the API tests at an external base URL or binary:
- No env hook exists today (grep for GP_TEST_BASE, TEST_BASE, BASE_URL, GP_API in tests/ and scripts/ found nothing).
- `base` is set once, in `startInstance` (`instance.js:194`). `Api` (`instance.js:72-150`) is a plain fetch client, so HTTP-only calls already work against any base.
- To aim the spawn-style tests at an external binary, add a branch in `startInstance`: if `GP_TEST_BASE` is set, skip the spawn and use it as `base`; if `GP_TEST_BINARY` is set, spawn that instead of `node src/server/index.js` (`instance.js:181`). The test still creates its own data dir, but an external server only sees it if it reads `GHP_DATA_DIR`, which the test sets in the env.
- The 39 in-process files cannot be pointed at a URL: they import the Node app. They need rewriting to HTTP access (or a mode that reads `base` from env). How many still pass over HTTP alone: UNKNOWN.
- Several tests read the data dir directly (section 3). An external backend would have to write the same on-disk format, or those assertions would need to go through the HTTP API.

## 3. tests/api classification (73 files)

Harness: `inproc` = startInProcess (imports app and paths internals); `spawn` = startInstance (or bootRecovery); `none` = starts no panel.
Fs column: approximate count of lines calling fs.read/write/mkdir/rm/copy/rename/exists/append/unlink (grep, not exact).
Class: HTTP-only = spawn harness, no src import; Internals = imports src/server modules directly (in addition to the harness, if any); Data-dir = fs count of 10 or more, so the test probably reads or writes the panel data folder or installDir directly (rough; verify by reading).

| File | LOC | Harness | Imports server internals | Fs calls (approx) | Class |
|---|---|---|---|---|---|
| activitySearch.test.js | 114 | inproc | none beyond harness | 3 | Internals (harness) |
| appearance.test.js | 141 | inproc | none beyond harness | 6 | Internals (harness) |
| applyUpdateScript.test.js | 209 | none (runs an update script directly) | none | 41 | Data-dir |
| asaSeparateConfigs.test.js | 63 | inproc | perServerConfig.js | 5 | Internals |
| auditTrail.test.js | 183 | inproc | secretsStore.js, activityLog.js, auditFeed.js | 1 | Internals |
| auth.test.js | 173 | inproc | none beyond harness | 0 | Internals (harness) |
| autostart.test.js | 62 | spawn | none | 2 | HTTP-only |
| backupArk.test.js | 71 | inproc | launchOptions.js | 3 | Internals |
| backupExclusions.test.js | 76 | inproc (+ execFileSync) | none beyond harness | 4 | Internals (harness) |
| backupMinecraft.test.js | 133 | spawn | backupService.js (propertyValue) | 5 | Internals (pure helper) |
| backupSkip.test.js | 136 | spawn | none | 3 | HTTP-only |
| backups.test.js | 676 | spawn (+ spawn of tar) | tarZip.js | 33 | Data-dir, Internals |
| communityInvite.test.js | 151 | inproc | none beyond harness | 0 | Internals (harness) |
| communityInviteExpired.test.js | 34 | inproc | none beyond harness | 2 | Internals (harness) |
| communityListenerLimits.test.js | 56 | inproc | communityListener.js | 0 | Internals |
| communityPack.test.js | 304 | inproc | communityListener.js, modLock.js, packShare.js | 8 | Internals |
| communityView.test.js | 510 | spawn | none | 8 | HTTP-only (also raw net/http) |
| configBom.test.js | 51 | inproc | none beyond harness | 5 | Internals (harness) |
| consoleScope.test.js | 161 | inproc | roleStore.js, userStore.js | 0 | Internals |
| creation.test.js | 184 | inproc | none beyond harness | 3 | Internals (harness) |
| creationJobs.test.js | 92 | inproc | none beyond harness | 2 | Internals (harness) |
| destinationAlerts.test.js | 127 | inproc | secretsStore.js, backupDestinations.js, notifier.js | 3 | Internals |
| discordAddress.test.js | 59 | inproc | pollingService.js | 0 | Internals |
| discordBot.test.js | 210 | spawn (uses fakeDiscord) | none | 1 | HTTP-only |
| exportBundle.test.js | 144 | spawn | none | 1 | HTTP-only |
| files.test.js | 329 | inproc (+ supertest) | roleStore.js, userStore.js, routes/files.js | 22 | Internals, Data-dir |
| foreignProcess.test.js | 85 | spawn (+ spawn/execFileSync) | none | 0 | HTTP-only (Windows process checks) |
| hang.test.js | 83 | spawn | none | 0 | HTTP-only |
| history.test.js | 106 | inproc | none beyond harness | 5 | Internals (harness) |
| importBundle.test.js | 221 | spawn | none | 5 | HTTP-only |
| launchOptions.test.js | 63 | inproc | none beyond harness | 4 | Internals (harness) |
| lifecycle.test.js | 162 | spawn (+ spawn) | none | 3 | HTTP-only |
| manage.test.js | 217 | spawn | presetService.js (keepIdentity) | 14 | Internals, Data-dir |
| metrics.test.js | 118 | spawn | none | 2 | HTTP-only |
| minecraftOps.test.js | 161 | inproc | playerAdmin.js, pollingService.js | 9 | Internals |
| mods.test.js | 710 | spawn | modService.js, tarZip.js | 47 | Internals, Data-dir |
| motd.test.js | 65 | inproc | none beyond harness | 3 | Internals (harness) |
| network.test.js | 127 | spawn | none | 0 | HTTP-only |
| offsite.test.js | 262 | spawn (+ fakeS3) | none | 15 | Data-dir (S3 stand-in) |
| panelUpdate.test.js | 160 | inproc | releaseVersions.js | 3 | Internals |
| panelUpdateTrust.test.js | 117 | inproc (+ undici MockAgent) | none beyond harness | 0 | Internals (harness) |
| passwordChange.test.js | 41 | inproc | none beyond harness | 0 | Internals (harness) |
| playerAdmin.test.js | 233 | spawn | none | 11 | Data-dir |
| portDefaults.test.js | 52 | inproc | none beyond harness | 0 | Internals (harness) |
| ports.test.js | 277 | spawn (+ net) | none | 12 | Data-dir |
| preferences.test.js | 100 | inproc | none beyond harness | 2 | Internals (harness) |
| publicAddress.test.js | 96 | spawn | none | 1 | HTTP-only |
| rconRotation.test.js | 194 | spawn (uses runStandIn) | none | 5 | HTTP-only (Windows process names) |
| recovery.test.js | 58 | spawn via bootRecovery | none | 0 | HTTP-only |
| recoveryLoop.test.js | 38 | spawn via bootRecovery | none | 0 | HTTP-only |
| recoveryOff.test.js | 26 | spawn via bootRecovery | none | 0 | HTTP-only |
| removal.test.js | 176 | spawn | none | 21 | Data-dir |
| roleRoutes.test.js | 283 | inproc | roleStore.js, userStore.js | 1 | Internals |
| roles.test.js | 127 | inproc | roleStore.js, userStore.js | 0 | Internals |
| schedules.test.js | 260 | spawn | none | 0 | HTTP-only |
| scopedAccess.test.js | 164 | inproc | activityLog.js, windowlessLauncher.js | 4 | Internals |
| secretsLocation.test.js | 67 | spawn (+ execFileSync) | none | 6 | Data-dir |
| selfUpdate.test.js | 421 | spawn | tarZip.js | 32 | Data-dir, Internals |
| serverLocations.test.js | 97 | inproc | none beyond harness | 3 | Internals (harness) |
| servers.test.js | 141 | spawn | none | 8 | Data-dir |
| sessionLabel.test.js | 96 | spawn | none | 0 | HTTP-only |
| sessionStreams.test.js | 39 | spawn | none | 0 | HTTP-only |
| sessions.test.js | 157 | inproc (+ jsonwebtoken) | secretsStore.js, userStore.js, sessionStore.js | 1 | Internals |
| setup.test.js | 119 | inproc | none beyond harness | 3 | Internals (harness) |
| sharedSaves.test.js | 113 | inproc | launchOptions.js (flagValue) | 13 | Internals, Data-dir |
| signedUpdates.test.js | 181 | spawn | updateSignature.js | 2 | Internals |
| tags.test.js | 84 | inproc | none beyond harness | 1 | Internals (harness) |
| updateSafety.test.js | 467 | spawn | none | 17 | Data-dir |
| uploadsAndLimits.test.js | 104 | inproc | artService.js | 4 | Internals |
| valheimConfig.test.js | 63 | inproc | none beyond harness | 3 | Internals (harness) |
| visibility.test.js | 221 | spawn | none | 3 | HTTP-only |
| webInstall.test.js | 169 | inproc | gameTemplates.js, webInstall.js | 6 | Internals |
| zipInstall.test.js | 166 | inproc | gameTemplates.js, zipInstall.js | 9 | Internals |

Totals (73 files, 11,936 LOC): 39 inproc, 30 spawn, 3 spawn via bootRecovery (recovery*.test.js), 1 none (applyUpdateScript). Only the 73-file total and the harness split are counted exactly; the class split is rough (HTTP-only is about 25 files; the rest are Internals or Data-dir, exact split UNKNOWN until each file is read).

Windows references: about 53 API files mention `.exe`, PowerShell, tasklist, taskkill, System32, cmd, or `windowsOnly` (grep, approximate).

## 4. tests/unit by module

184 files, 30,919 LOC. Grouped by the first src import in each file. Approximation: a file that imports several modules is counted once, under the first one in file order.

| Module group (first src import) | Test files |
|---|---|
| server/data: games, gameTemplates, portRules (game-* and template tests) | 90 (88 are game-*.test.js) |
| server/services (all services) | 43 |
| server/paths.js | 15 |
| server/util | 14 |
| no src import (scripts, docs, guides, apiSupervisor, electron) | 9 |
| server/data: stores, roles, permission catalog, modTemplates | 6 |
| server/middleware | 4 |
| server/config | 3 |

Pure-function candidates (easy to port and match in Rust), judged by name only and not read: properties.* (fast-check), redact, schedule, tarNames, configSchema, crashPolicy, countdown, cloneRewrite, passwordRules, templateConfigs, portRules.

Process or filesystem heavy (verified by grep for spawn, execFile, startInstance, startInProcess): archiveFormats, lockDownDataDir, processCheck, readJson, serverBundle, updateSignature. Other unit files that use fs or processes: UNKNOWN (not counted).

Unit files with no src import: apiSupervisor, auditProd, docLinks, electronUrlRules, guides, i18nKeys, lineDiff, measureCompression, valheimLaunch. They test scripts, docs, or Electron, not the backend, so they are not a parity oracle.

## 5. tests/desktop, tests/clean-machine, tests/real

| Path | Purpose | Prerequisites |
|---|---|---|
| tests/desktop/windowModes.test.js (241) with helpers.js (74) and taskbar.ps1 (39) | Checks the panel's window modes start, show and find real stand-in game processes and taskbar windows | Interactive Windows session; powershell; run by `npm run test:desktop`. Never kills java.exe by image name (comment in the file) |
| tests/clean-machine/smoke.mjs (315) | First-run check on a fresh machine: unzip the packaged app, go through first run in a real browser, create a real Conan Exiles server (SteamCMD), start, change ports, stop, delete | Packaged zip path argument; playwright-core; Windows (C:/gp-clean); network and SteamCMD (about 10 GB, per the header); run by clean-machine.yml; `--no-conan` skips the game |
| tests/real/lib.mjs (150) | Shared helpers for real-install tests (testbed folder, panel start, get/post) | Windows; C:\gp-testbed (GP_TESTBED); panel port 7100 |
| tests/real/conformance.mjs (503) with games.mjs (214) | Puts one templated game through checks against a real install and records mismatches | Real install area, allowed ports (7100, 7101, 8892-8895), free disk, no real servers running |
| tests/real/install-conan.mjs (43) | Installs a real Conan Exiles server through the panel (about 10 GB) | Windows, SteamCMD, network, ports 8892-8895 |
| tests/real/ops-conan.mjs (205) | Operations (start, backup, restore, crash recovery, presets, clone, workshop mod) on the real Conan server | Output of install-conan.mjs; run by hand |
| tests/real/self-update.mjs (328) | Real "Update now" end to end against the packaged app and a stand-in GitHub release | `npm run package` first (dist/win-unpacked); Windows |
| tests/real/community-view.mjs (177) | Community view against a real Cloudflare quick tunnel and a real browser | Internet; cloudflared download; ports 7100, 7101; run by hand |
| tests/real/windows-probe.ps1 (57) | Lists taskbar windows as JSON (conformance takes one before and after a start) | Windows PowerShell |
| tests/real/run-window-batch.sh (18) | Runs the real-install check for several games in one window mode | Bash (Git Bash); real games installed |

## 6. package.json scripts and CI

package.json scripts (relevant):
- `test`: `node --test --test-concurrency=4 "tests/unit/**/*.test.js" "tests/api/**/*.test.js"`
- `test:desktop`: `node --test "tests/desktop/**/*.test.js"`
- `test:all`: `node --test --test-concurrency=4 "tests/**/*.test.js"` (any *.test.js under tests/, so this includes desktop; the .mjs files in tests/ui, tests/real, tests/clean-machine do not match)
- `check:guides`: `node scripts/build-guides.mjs --check`
- `setup`: `npm ci && npm --prefix ui ci`; `build:ui`; `package`: `npm run build:ui && electron-builder`

CI (.github/workflows):
- test.yml: 4 Linux shards (ubuntu-latest) run `node --test --test-concurrency=4 --test-shard=N/4 $(node scripts/test-files.mjs)`, which lists tests/unit and tests/api `*.test.js`. 2 Windows shards (windows-latest) run `scripts/test-files.mjs windows` (files matching makeFakeGame, runStandIn, killFakeGames, sweepProcessesUnder, copyNodeWithoutConsole, windowsOnly, onWindows, process.platform, checkProcess, tar.exe, System32); pushes to main and releases run everything. An interface job runs `npm --prefix ui test` and `build-guides.mjs --check`. A browser job runs `tests/ui/<suite>.mjs` on Linux (GP_CHROME).
- release.yml calls test.yml for its tests job, with browser tests skipped.
- clean-machine.yml: windows-latest, `npm run setup`, `npm run package`, then `node tests/clean-machine/smoke.mjs $zip $flag`.
- audit.yml: `node scripts/audit-prod.mjs` (a dependency audit, not a backend test).

Note: the test.yml header comment says "about 105 files" for unit and api. On disk there are 184 unit plus 73 api files (257). The comment is probably stale; UNKNOWN which is current.

## Notes

- Almost every API test spawns the real panel (`src/server/index.js`) and talks HTTP. The in-process harness (39 files) imports `app.js` and `paths.js`, so it needs a rewrite before it can run against an external URL.
- No env var exists today to point tests at an external base URL or binary. The natural hook is `startInstance` at `tests/helpers/instance.js:181` and `:194`.
- Windows coupling sits mainly in winEmulation.js, winshim/, fakeGame.js (copy vs symlink, sweep), and about 53 API files that mention `.exe`, PowerShell, tasklist, taskkill, System32, or `windowsOnly`.
- winshim/SystemRoot/System32/tar.exe was not read (87 bytes); its content is UNKNOWN.
- Unit tests: 184 files, 30,919 LOC. About 90 are game-template and port-rule tests (data tables, probably easy to port); 43 test services and 14 test util.
- The spawned tests use real timing (`sleep`, `until`). A parity run against a Rust backend would need the same timeouts and may be slower.
- Desktop, clean-machine and real/ suites are Windows-only, manual or external; they are not part of the CI parity oracle.
- Several counts are grep-based approximations (fs calls, the unit grouping, the Windows reference count); UNKNOWN where a file was not read.
