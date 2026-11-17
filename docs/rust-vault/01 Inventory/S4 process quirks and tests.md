---
tags: [inventory, s4]
---
# S4 process quirks and tests

Read-only survey for the Rust process engine (S4). Sources: `git log --follow` and `git show --stat` on the listed process files, short reads of selected diffs, and the current tree. Where a fact could not be confirmed from these, it says "unclear".

## A. Quirks and fixes the Rust code must keep

Rule column = what the Rust engine has to do. Commit hashes are from `git log`.

| commit | file | symptom before the fix | rule the Rust code must keep |
|---|---|---|---|
| c93eb1f | serverControl.js, windowlessLauncher.js | A server crashed during shutdown and left its JVM running. Panel saw it offline, but the process still held the log, so Start failed with EBUSY. | Before a start, a recorded leftover pid is stopped, unless the server is online or the pid was recorded less than 120 s ago (`LEFTOVER_MIN_AGE_MS`). That case is refused with 409 ("still starting"). The pid record carries a start time `at`. A log that is still locked gives a plain message, not a raw EBUSY. |
| 747fcf6 | serverResourceStats.js (not in the listed files) | Minecraft CPU/RAM blank: the version match in the command line missed, so the server looked stopped. | A Java process listening on the server's game or RCON port is that server. Version/launcher text matching is only a fallback. The sampler reports listening TCP ports per process. Covered by `serverResourceMatch.test.js`. |
| fd1b895 | serverProcesses.js, serverControl.js, serverState.js, pollingService.js, crashWatcher.js, routes/control.js | A failed or timed-out process listing (busy PC) returned `[]`, read as "nothing running". Panel allowed a second start, reported offline, or skipped graceful stop. | A failed lookup is `unknown` (null), never empty. Unknown counts as running for: refusing a second start, refusing backup/restore/delete of live files, staying online in the poll. Stop answers 503 and asks to retry, instead of acting on a guess. Crash watcher treats unknown as "can't tell" (`alive: null`). |
| c228c80 | serverProcesses.js, serverControl.js, serverWindows.js, pollingService.js | Stop and status matched by image name, so stopping one server closed every same-named program on the PC (for example all Valheim servers). | Only programs whose path is under this server's own folder (`serverRoots`) are the server's. Same-named programs elsewhere are "foreign" and left alone. If only foreign ones exist, Stop says so and does nothing. |
| e3ab4ff | serverOps.js, serverIntent.js, serverLifecycle.js, activityLog.js | Concurrent start/stop/backup/update races on one server. | Per-server lock (`runOperation`). A second job is refused with `BusyError` unless it asks to wait; scheduled work queues in order. Intent flag per server: `running` set at start, `stopped` set at stop (`setIntent`). Intent time (`intentSince`) tells the crash watcher a hand start/stop happened. |
| 18f89d0 | serverOps.js, routes/control.js | A stop or start had to wait behind a start still in progress for minutes. | Stop (and Start) may interrupt the wait for a server that is still starting. The lock wait is abortable. |
| 8ebe371 | serverControl.js | Starting an already-running server launched a second copy. | Start of a running server is refused, before anything is launched. Update without SteamCMD is checked before any server is stopped. |
| 1e96a24 | serverControl.js (`stopGraceMs`) | SCUM and Satisfactory lost their world on a 15 s stop. | Grace before forced kill: 30 s for `satisfactory` and `scum`, 15 s for every other type (and for no type). Covered by `stopGrace.test.js`. |
| a90e539 | serverControl.js | Satisfactory stop too short (same root cause as above). | Same rule as 1e96a24 (Satisfactory 30 s). |
| 593cdf8 | rconClient.js, serverControl.js, autoUpdateService.js | Conan RCON stamps replies with request id minus one, so standard clients time out. Conan also has no `saveworld`/`stop`; unknown commands are silently ignored. Stop gave up when RCON was silent. | Conan uses its own client: one command at a time, next reply is the answer. A server closing the connection during Shutdown counts as an empty success. Stop falls back to closing the process directly when RCON fails (the process is identified first, by folder). Stop command for Conan is `Shutdown`. Error text carries the real reason. |
| 814e14c | rconClient.js | Palworld RCON replies out of step, like Conan. | Palworld replies are matched in the out-of-step way too. Covered by `palworldRcon.test.js`. |
| 314ed0e | serverControl.js (`sendTelnetSave`) | Soulmask world not saved before a stop. | Before a stop, a per-game save command is sent over the game's telnet console (default `saveworld`, a line break in the command is refused), then a settle wait (5 s by default). |
| 30c8797 | crashPolicy.js, crashWatcher.js | A running but silent server (hang) was restarted at once, which can kill a world mid-save. | Default: report `unresponsive` once and never restart. A server with the hang setting (`unresponsiveMinutes`, default 10 in serverOptions.js) is restarted after that many minutes unresponsive, reason `hung`. Restart kills the program; the state is not reset until it comes back online. |
| 9d2154d | crashPolicy.js, crashWatcher.js | Crash loops and restarts of servers the user had stopped. | Only servers the watcher has seen online (`up`) count as crashed. Grace before a crash is judged: 45 s (`graceSec`). Give up after 3 restarts in a 15 min window (`maxRestarts`, `windowMin`), and say so once (`gaveUp`). A restart gets 10 min to load (`startupGraceMin`), but only while the program is still alive. A server stopped by hand is never restarted (intent check). A fresh hand start clears give-up. |
| 2c14768 | crashWatcher.js, serverState.js | One process listing per server per poll was too costly. | Many servers are answered from one shared listing (`listByNameShared`, 1.5 s TTL) per poll. |
| e323b18 | pollingService.js | Stopped servers showed online for a long time; the first poll was never pushed to clients. | A server with no check yet reads offline. The first poll result is broadcast even with no previous snapshot. |
| 870346f | pollingService.js | Servers showed as "Unknown" type until polled. | Static fields (type, sessionName, serverPassword, joinAddress) are seeded from config before any poll. |
| e5fbbda | serverWindows.js, windowlessLauncher.js, serverControl.js | Taskbar consoles for every game (`start /MIN`). Hide helper failed with 2+ servers (PowerShell 5.1 unrolls one-element JSON arrays). Helper never ran detached. A hide watcher still running after a window was restored hid it again. | Window modes per server: minimized, hidden, windowless. Hidden mode hides at launch, then keeps hiding for 90 s (25 s and 45 s in the other paths, see serverWindows.js:168/180). Windowless: panel starts the program itself, output goes to a log, pid is recorded. Restoring a window writes a cancel flag under `state/window-cancel` (hashed name) and watchers stop for that server. JSON to PowerShell is always an array. Hide must work with no console attached. |
| b50f2f5 | windowlessLauncher.js, launchCapture.js | Minecraft has no program name; stopping by name (`taskkill /IM java.exe`) would hit every Java server on the PC. | For a server with no usable image name, stop uses the recorded pid only. Command line is captured from the running process (launchCapture). |
| 0816763 | launchCapture.js, windowlessLauncher.js, serverWindows.js | Terminal-hosted consoles stayed visible; Java servers could not be matched for No window. | Console windows hosted by Windows Terminal are hidden. Java servers are matched by their ports. Start-script file writes (steam_appid.txt) are carried into the launch. |
| (unclear) | windowlessLauncher.js `rotateIfLarge` | Log grew without bound. | Log file rotates at 5 MiB (`MAX_LOG_BYTES`) to a single `.1` file, at launch, before the new run is appended. A `--- started <iso> ---` marker is written at each start. Introducing commit not confirmed (file first appears in e5fbbda). |
| (unclear) | windowlessLauncher.js `pidIsStill`, processCheck.js `sameImage` | Pid reuse: a recorded pid now belongs to another program; long Unreal names never matched when cut. | A recorded pid is trusted only if its current image name equals the recorded `exe` (full name, case-insensitive). `sameImage` accepts a name cut to 25 characters. Commit that added the 25-char rule not confirmed. |
| (unclear) | windowlessLauncher.js `getRecordedPid` | Pid file survives a panel restart. | Pid file is `state/server-pids.json` (`{ pid, exe, at }` per server). A stale entry is ignored when its pid fails the image check. |

Missing from the commit list but noted in code: `forgetPid` runs after every stop path, so a stopped server has no recorded pid (serverControl.js:242, 264, 273).

## B. Tests that cover the process area

"Fake" = uses `tests/helpers/fakeGame.js`. "Rust" = runs under `GP_TARGET=rust`. In `instance.js` that flag starts `godlyd` in front of the Node app, so API tests using `startInstance` still exercise Node process code. `GP_TARGET` is read only in `tests/helpers/instance.js`, not in package.json. Unit tests import Node modules directly and never run under it.

### B1. API tests (tests/api)

| file | covers | fake | Rust |
|---|---|---|---|
| hang.test.js | Running but silent server: says it once; restarts only the one that asked, after its time; leaves the other alone | yes (`hang` RCON command) | yes (startInstance) |
| foreignProcess.test.js | Stop refuses a server whose own program is not running (the foreign one is left); stops its own copy and leaves another with same name running | yes (two fakes) | yes |
| lifecycle.test.js | Start, starting state, comes online; intent recorded; refuses start when running; stop waits, refuses other actions meanwhile, ends offline; stop then start holds the lock; wait not refused for minutes | yes | yes |
| recovery.test.js | Recovery off until asked, admin only; restarts a server that dies; not one stopped on purpose | yes (`crashAfterMs`, via recoveryFixture) | yes |
| recoveryLoop.test.js | Gives up after repeated crashes and says so; fresh tries after a manual start | yes (recoveryFixture) | yes |
| recoveryOff.test.js | With recovery off, a crashing server is never touched | yes (recoveryFixture) | yes |
| autostart.test.js | Start-with-panel for the one that asked, not the other; option reported back | yes | yes |
| visibility.test.js | Logs (tail, follow, search, masking), players list and history, webhook | yes | yes |
| consoleScope.test.js | Console command allow-list by role; refused commands never sent; denied entries logged without arguments | no (inprocess + instance, RCON) | yes |
| rconRotation.test.js | RCON password rotation: admin only, preview, refuses running or no-password servers, shared files rotated together, rollback | no | yes |
| playerAdmin.test.js | kick/ban/whitelist/op via RCON and list files; refuses second command in one line | yes (`kick`/`ban` etc. in fake) | yes |
| minecraftOps.test.js | Operator list files and level changes; refuses changes while running | no (inprocess) | yes |
| schedules.test.js | Scheduled restart of running servers only; console command; timed schedules; missed run skipped | yes | yes |
| backupSkip.test.js | Scheduled backup skipped when nothing changed; manual never skipped | yes | yes |
| backups.test.js, backupMinecraft.test.js | Backups around server stop/start (not read in detail) | yes / no (backupMinecraft: unclear) | yes |
| ports.test.js | Port rules; game port + 1 reserved; changes refused for running servers | no | yes |
| removal.test.js | Deleting servers; refuses imported ones; running check (not read in detail) | no | yes |
| selfUpdate.test.js, updateSafety.test.js | Updates stop the server, SteamCMD checks (not read in detail) | yes (selfUpdate); unclear (updateSafety) | yes |
| creation.test.js | Creation and port defaults (not read in detail) | no | yes |
| sessions.test.js, auth.test.js, roles*.test.js | Sign-ins and roles; no process behaviour | no | yes (auth routes are owned by godlyd per cf82388) |

Other API tests that import `instance.js` and mention servers (golden, metrics, mods, network, offsite, sharedSaves, sessionLabel, tags, importBundle, exportBundle, manage, discordBot, destinationAlerts, applyUpdateScript, communityInvite, creationJobs, and others) were not read; they run under Rust the same way. Whether they touch the process engine: unclear.

### B2. Unit tests (tests/unit)

| file | covers | fake | Rust |
|---|---|---|---|
| crashPolicy.test.js | Pure `step()`: only seen-up servers judged; grace; restart; load time; give up; window counting; hang (unresponsive, then restart on time); off setting | no | no (pure logic; port needed) |
| serverOps.test.js | Per-server lock: busy refusal, release on throw, per-server isolation, queueing, early answer keeps lock | no | no |
| serverProcesses.test.js | Own vs foreign split; failed lookup is unknown, never gone; shared listing (fast-check properties) | no | no |
| stopGrace.test.js | Grace 30 s for satisfactory and scum, 15 s otherwise | no | no |
| processCheck.test.js | Image name matching (long/short, case); spawns real processes | yes | no |
| directLaunch.test.js | Pack launches on Windows only; program, folder, args passed separately; never via cmd | no | no |
| serverResourceMatch.test.js | Java process identified by listening ports; tie-break by port; fallback by loader version | no | no |
| batchLaunch.test.js | Start-script reader: set, cd, %VAR%, pushd, start flags, nested scripts, ^ continuation, PowerShell wrapper, file writes | no (instance: yes) | no |
| conanRcon.test.js | Conan RCON client: id-minus-one replies, wrong password, Shutdown close, unanswered command timeout | no | no |
| palworldRcon.test.js | Palworld RCON out-of-step replies, several commands per connection, wrong password | no | no |
| rconReplies.test.js | Standard RCON reply parsing; negative length refused (spin bug) | no | no |
| telnetSave.test.js | Telnet save command default and per-game; line break refused | no | no |
| telnetClean.test.js | Cleaning 7 Days telnet output (real transcripts) | no | no |
| playerAdminCaps.test.js, playerNames.test.js, playerTrackerNames.test.js | Admin capability lists, player names | no | no |
| valheimLaunch.test.js | Valheim launch options, argument round trip | no | no |
| schedulerReenable.test.js | Re-enabled schedule counts from now | no | no |
| perServerConfig.test.js | Config paths for a server folder | no | no |

Not found: no unit test for `windowlessLauncher.js`, `serverWindows.js`, `launchCapture.js`, `pollingService.js` (the "never online until checked" and first-broadcast rules), `serverIntent.js`, `rconClient.js` beyond the Conan and Palworld clients, `rconRotation.js` (covered only through the API test), or `runOperation` in `serverLifecycle.js`. Whether any of these is covered indirectly: unclear.

### B3. Real-game tests (tests/real)

These run against real installs and are not part of `npm test`. `conformance.mjs`, `games.mjs`, `lib.mjs`, `ops-conan.mjs`, `install-conan.mjs`, `community-view.mjs`, `run-window-batch.sh`, `windows-probe.ps1` were listed, not read in full. `self-update.mjs` uses the fake game (`makeFakeGame`). Whether the real-game files run under `GP_TARGET=rust`: unclear.

## C. The fake game (tests/helpers/fakeGame.js)

What it is: a copy of `node.exe` renamed to the server's image name (`exe`, default `fakegame.exe`), so the panel's process checks see it as a real program. On Windows it is a full copy (about 100 MB each); elsewhere a symlink. It runs `fakegame.cjs`, started by a `Start_Fake.bat` that does `start /MIN "<name>" <exe> fakegame.cjs ...`. `makeFakeGame` returns a server entry with `type: "conan"`, `method: "rcon"`, `processName: exe`.

What it simulates:

- **Ports**: one TCP listener, Source RCON on `127.0.0.1:<rconPort>`. It binds nothing else. With `ports`, the game port and query port are only flags on the command line (`-Port= -QueryPort=`) and Game.ini/ServerSettings.ini text. No UDP game port, no query port, no A2S. Port-adoption by listening port (747fcf6) cannot be exercised, and the Java-only rule would not match a `fakegame.exe` anyway.
- **RCON**: Source packets. Auth replies with id 0 (Conan style) unless `--standard-rcon`. Wrong password gets id -1. Commands:
  - `Shutdown`, `stop`, `DoExit`: close the socket and exit 0 about 150 ms later, writing "saved on exit" to `world.sav`.
  - `crash`: `process.exit(1)` at once.
  - `hang`: destroys the socket and closes the RCON listener, but the process keeps running (an interval keeps it alive). This is the "running but silent" state for hang.test.js.
  - `saveworld`, `save-all flush`, `Save`: appends "saved on command" to `world.sav`.
  - `listplayers`: lists names from `players.txt`.
  - `kick`, `ban`, `pardon`, `whitelist add/remove`, `op`, `deop`: edit JSON list files in the server folder.
  - Any other command: replies `ok`.
- **Crash on a timer**: `--crash-after <ms>` exits with code 1 after that time (`crashAfterMs`).
- **Output**: `ConanSandbox/Saved/Logs/game.log`, one timestamped line per event ("server starting", "rcon listening", "rcon: <cmd>", "crashing", "server stopping"). Nothing goes to stdout or stderr. `gameLog()` reads it.
- **World**: `ConanSandbox/Saved/world.sav`, created at start, appended on save and exit. Used by backups.
- **Config**: Game.ini and ServerSettings.ini (with `ports`), so RCON port and password can be read and rotated.

What it does not simulate:

- **Slow start**: it starts listening almost at once (`rcon listening` is logged on bind). No delayed load, no startup hang.
- **Slow or ignored stop**: no delay option. Shutdown exits after 150 ms. No way to make a stop take 15 s or 30 s, so the grace-and-force-kill path (stopByPid and gracefulThenForceKill) cannot be tested for a slow exit except through the forced path. Behaviour on a non-forced close request (`taskkill` without `/F`, or a Unix SIGTERM): the script installs no signal handler, so a close request is probably ignored and the force path runs. Unclear for a console-less process on Windows.
- **Leftover after crash during shutdown** (c93eb1f): not simulated. A test would need a process that survives its own exit or holds the log file. Locked-log EBUSY is not simulated.
- **Pid reuse**: not simulated.
- **Log growth and rotation**: no rotation test; the fake writes a few lines per event, nowhere near 5 MiB, unless a test writes more.
- **Resource use**: no CPU or RAM load; the stats path is not exercised by a meaningful number.
- **Window behaviour**: `start /MIN` only; no hidden or windowless output beyond the start script. Hide watchers and the cancel flag are exercised only by what the panel does to the console, which the fake does not show.
- **Source query (A2S) and game UDP**: none.
- **Multi-process trees**: one process per server; no child processes or launcher-then-server chain (the case in b50f2f5 and e5fbbda).

Is it enough for the S4 soak (20 servers, 24 h start/stop/crash)?

- It covers the loop: start, online check through RCON, stop by RCON, crash by `crash` or `--crash-after`, hang by `hang`, and log and world writes. Enough to drive the logic for 20 servers.
- It is missing for a soak: a slow-stop mode, a stop that ignores close requests, a leftover-process mode (process survives its own exit), a locked-log mode, a game port that is actually bound, a pid-reuse case, and a way to grow the log past 5 MiB. Without these, the Rust engine's stop grace, leftover, and log-rotation rules are not tested by the soak.
- Cost: 20 servers on Windows means 20 full `node.exe` copies (about 2 GB). Unclear whether the soak harness will share one copy.
- No soak harness exists in the tree in what was read; tests/real and tests/clean-machine were not read in full.
