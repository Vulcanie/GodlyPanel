---
tags: [inventory, rust]
stage: S6
---

# S6 scheduler and ops (Node inventory)

Source of truth: `src/server/services/{scheduler,schedule,storageService,metrics,metricsSampler,crashPolicy,crashWatcher,logService,notifier}.js`, `src/server/routes/{operations,dashboard,settings,panelRoutes,api}.js`, `src/server/index.js` (timers), `src/server/timerManager.js`. Paths below are relative to `src/server/` unless stated. Data paths are under `paths.dataDir` (the `data/` folder).

## 1. Exported functions

**services/scheduler.js**
- `initScheduler()`: loads `schedules.json` (missing or bad file gives an empty list). Does not re-validate the tasks it loads.
- `listTasks()`: every task plus `nextRunAt` (ISO or null) and `running`.
- `addTask(input)`: validates, gives a `randomUUID` id, persists.
- `updateTask(id, input)`: merges and re-validates. Returns null if the id is unknown.
- `removeTask(id)`: boolean.
- `forgetServerInSchedules(name)`: removes the server from every task; drops tasks left with no servers. Called from `DELETE /api/server/:serverName`.
- `runCountdown(server, minutes, action, {sleepFn, isRunning})`: the "N minutes left" warnings (see section 2).
- `runTask(id, {manual})`: runs one task on all its servers. Returns `{results}` or `{alreadyRunning: true}`.
- `tickScheduler(now)`: decides what is due. Called every 15 s.
- `schedulesFile`: the path constant.
- Internal, not exported: `persist`, `describe`, `runOnServer`.

**services/schedule.js** (pure)
- `KINDS` = backup, restart, update, command, announce.
- `nextDaily(time, days, afterMs)`: next local HH:MM strictly after `afterMs`, on one of `days` (0 = Sunday), or any day when null. Searches today plus 8 days.
- `dueAt(task)`: epoch ms the task is next due, or null.
- `decide(task, now, catchUpMs)`: returns `wait`, `run` or `skip`.
- `validateTask(input, knownServers)`: returns the cleaned task or throws an Error with `status = 400`.

**services/storageService.js**
- `folderOf(server)`, `storageRoots()`, `initStorage()`, `getStorage()`, `rescan()`, `assertStorageHeadroom(estimatedBytes, targetDir)`, `formatBytes(bytes)`.
- Internal: `normalise`, `measureRoot` (runs `workers/dirSizeWorker.js`), `readVolumes`.

**services/metrics.js**
- `addSample(key, values, now)`, `flushAll()`, `forgetMetrics(key)`, `readSeries(key, range, now)`, `readMinutes(key, spanMs, now)`, `bucketize(points, bucketMs)`, `RANGES`, `metricsDir`.
- Internal: `add`, `toPoint`, `append`, `trim`, `flushMinute`, `readPoints`, `fileFor`.

**services/metricsSampler.js**: `sampleOnce()`.

**services/crashPolicy.js** (pure): `initialState()`, `step(state, {online, alive, now}, cfg)`.

**services/crashWatcher.js**: `recoveryState(name)`, `resetRecovery(name)`, `checkServersOnce(now)`, `startAutoStartServers()`. Internal: `cfg`, `restart`.

**services/logService.js**: `redactSecrets(text)`, `listLogs(server)`, `readLog(server, id, opts)`, `searchLog(server, id, term, opts)`. Internal: `resolveLog`, `readRange`, `hashOf`, `exists`.

**services/notifier.js** (disk part): `checkDisks()`.

**config/configSchema.js**: `FIELD_SPECS` (the settings field list), used by the settings route.

## 2. Schedule data model and semantics

**Where:** `paths.dataDir/schedules.json`. Shape: `{ schemaVersion: 1, tasks: [...] }`. Writes go through a serial write queue with an atomic JSON write. No migration code exists beyond the version number.

**Task fields:**
- `id`: random UUID, assigned on create. Never changed.
- `kind`: one of `backup`, `restart`, `update`, `command`, `announce`.
- `name`: trimmed, max 80 characters, may be empty.
- `servers`: unique names, 1 to 50. Each must exist at save time. A removed server is dropped by `forgetServerInSchedules`.
- `when`: one of:
  - `{type: "daily", time: "HH:MM", days}`. The time must match `^([01]\d|2[0-3]):[0-5]\d$`. `days` is null (any day) or a sorted unique list of 0 to 6. A full set of seven becomes null.
  - `{type: "interval", everyMinutes}`. Between 5 and 43200 (30 days). Whole numbers only.
  - `{type: "once", at}`. Stored as an ISO string in UTC.
- `options`:
  - restart and update: `warnMinutes`, default `[10, 5, 1]`. Whole numbers 1 to 120, unique, sorted longest first.
  - backup: optional `mode`, `stop` or `live`.
  - command: `command`, trimmed, 1 to 500 characters.
  - announce: `messages`, 1 to 30 entries. Each trimmed, non-empty, at most 200 characters, with no line breaks.
- `enabled`: default true.
- `createdAt`, `lastRunAt`, `lastStatus` (`ok`, `failed`, `skipped` or null), `lastMessage` (max 500 characters).
- `nextMessage`: the announce rotation index. Set by the runner, not by validation, and kept by `updateTask`.

**Reset rule (`updateTask`):** when `when` changes, or a disabled task is switched back on, `createdAt` becomes now and `lastRunAt` becomes null. Other edits keep the timing.

**Clock and recurrence:**
- Times are the PC's local time. There is no cron syntax.
- Daily is computed with the JS local-time constructor, so a time that does not exist on a spring-forward day is whatever JS resolves it to. The unit tests only check a time that exists. How an ambiguous fall-back time resolves is not tested.
- Interval: `base + everyMinutes`, where base is the later of `createdAt` and `lastRunAt`. Because `lastRunAt` is the completion time, the interval drifts by each run's duration.
- Once: due at `at`. After any run (`lastRunAt` set) it is never due again. `runTask` also sets `enabled = false` for a one-off, whatever the result.

**Missed-run policy:** the scheduler ticks every 15 s. A task is `wait` until due. It is `run` if it is at most 30 minutes late. Otherwise it is `skip`, and `tickScheduler` sets `lastStatus = "skipped"`, `lastRunAt = now`, and logs `schedule.skipped`. Daily and interval then count from that moment. No backlog runs.

**Quirk:** a skipped one-off keeps `enabled = true`, and its `nextRunAt` is null. Nothing turns it off.

**Concurrency:** a task id is in the `running` set while it runs, so a second run of the same task is refused. The manual run route still answers 202 when that happens.

**Task kinds and what each one calls:** each server runs in parallel. A failure on one server does not stop the others. Results are joined as `name: message; ...` (truncated to 500).
- **backup**: `runOperation(name, "backing up", createBackup(server, {kind: "scheduled", reason, mode, skipIfUnchanged: true}), {wait: true})` from `serverOps.js` and `backupService.js`. Returns "backed up", or "no changes since last backup, skipped" when nothing changed.
- **restart**: skipped with "wasn't running, so left alone" when the server is down. Otherwise `runCountdown` (`action` "restarting"), then `runOperation` "restarting" that calls `stopAndWait` and `startAndWait` from `serverLifecycle.js`. If the server does not come back online it fails with a message that points to the Logs tab. On success it logs `server.restarted.scheduled`.
- **update**: fails with "has no game update to run" unless `updateAppId` is set. Otherwise `runCountdown` (`action` "updating and restarting"), then `runOperation` "updating" calling `updateService.updateServer(server, {restart: true})` and awaiting `started.finished`.
- **announce**: skipped with "wasn't running, so nothing was announced" when the server is down. Otherwise `broadcast` from `serverLifecycle.js` sends the message at index `nextMessage` over RCON. The index advances and wraps. A failed send is an error.
- **command**: skipped with "wasn't running, so the command wasn't sent" when down. Otherwise `sendRconCommand` from `serverControl.js` (8 s timeout). Returns "sent (reply)".

**runCountdown:** nothing happens when the list is empty or the server is down. Steps are sorted longest first. For each step it sleeps the gap, re-checks that the server is still running (stopping quietly if not), and sends "Server {action} in N minutes. Please find a safe place to log off." Then it sleeps the last gap and sends "Server {action} now." Warnings use `warnPlayers`, which only logs a failure.

**Results:** `ok` when no server failed, otherwise `failed`. `lastRunAt` is set. The run is logged as `schedule.ran` or `schedule.failed`, with the server name when there is exactly one.

## 3. Timers

| Name | Where | Period | Config |
|---|---|---|---|
| scheduler | index.js | 15 s | fixed |
| crash-watch | index.js | 5 s | fixed |
| metrics | index.js | `metrics.sampleSec`, default 30 s (5 to 600) | `metrics.enabled`, default true |
| storage-scan | index.js | `storage.scanIntervalMs`, default 1 h (5 min to 24 h) | none |
| storage initial scan | index.js | once, 60 s after listen | none |
| disk-watch | index.js | 10 min | none |
| disk check at start | index.js | once, 30 s after listen | none |
| autostart | index.js | once, 12 s after listen, then spaced by `startup.autoStartDelaySec` | none |
| offsite-watch / offsite-retry | index.js | 30 min / 10 min | related, not S6 |
| panel-update-check | index.js | 6 h | `updates.check` |

Timers are registered in `timerManager.js` and wrapped with `setInterval`. Each is torn down by `stopAll`.

Other periods in these services:
- Disk-low alert repeats at most every 6 h per drive (`REWARN_MS`). It is re-armed once the drive is above the limit.
- Crash policy: `recovery.graceSec` 45, `recovery.maxRestarts` 3, `recovery.windowMin` 15, `recovery.startupGraceMin` 10. A hang restart needs `restartWhenUnresponsive` and `unresponsiveMinutes` (default 10, 1 to 240).
- Storage is "stale" when its last scan is older than 1.5 times `scanIntervalMs`, or has never run.

## 4. Storage stats

**Scanned roots** (`storageRoots`):
- the data folder
- the configured servers root (`paths.serversRoot`, from config)
- each server's `installDir` and `workingDir`

Roots that sit inside another root are dropped. The comparison is case-insensitive.

**Per-server folders** (`folderOf`): `installDir`, else the folder of `startScriptPath`, else `workingDir`. A folder inside a measured root is measured on its own for the per-server list. Its numbers are not added to the totals.

**The walk** (`workers/dirSizeWorker.js`, run in a worker thread):
- counts bytes and files recursively
- skips symlinks and junctions
- stops after 2,000,000 entries and marks the root `partial`
- an unreadable folder is skipped, not an error

**Concurrency:** `storage.scanConcurrency`, default 2, range 1 to 8. A `scanning` flag stops overlapping scans.

**Cache:** `paths.dataDir/cache/storage-usage.json` holds `{schemaVersion, totals, roots, folders, volumes, scannedAt, status, error}`. `initStorage` loads it and sets status to idle. `getStorage` adds live `volumes` (free and total bytes per distinct drive, from `statfsSync`), plus `quotaBytes`, `enforce`, `usedRatio` (null when there is no quota) and `stale`.

**Thresholds:**
- `storage.quotaBytes`: default 0, meaning no quota.
- `storage.enforce`: `off`, `warn` (default) or `block`.
- `assertStorageHeadroom` always refuses an install with `disk_full` when free space is under 1.2 times the estimate, whatever `enforce` says.
- The quota refuses an install with `storage_quota_exceeded` only in `block` mode, and only when the data is fresh and no root is partial. It never blocks a start.

**Disk-watch alerts** (`checkDisks` in notifier.js): `notifications.diskLowGB`, default 10, 0 turns it off. It checks the drives of `serversRoot`, `backups.dir` and the data folder. Below the limit it logs `disk.low` at warn level. The user-facing check route is `POST /api/settings/notifications/check-disks`.

## 5. Metrics sampling and history

**Sampling** (`metricsSampler.sampleOnce`):
- Key `system`: `cpu`, `ramMB`, `ramPercent`, from `getSystemStats`.
- Key `server:<name>` for each server: `cpu` and `ramMB` from `getServerStatsIfStale`, `players` (the online count), `up` (1 or 0).
- When the process lookup fails (null), `cpu` and `ramMB` are left out for that sample, not recorded as 0. A game that is up but not found among the processes is also left out.

**Files:** `paths.dataDir/state/metrics/<sanitised key>-<first 8 hex of the key's hex>.jsonl`, plus a `.hourly.jsonl` file beside each.
- Minute points are averages over the minute. `playersMax` is the peak of `players`.
- Hourly points average the minute points, with `players` as the hour's peak.

**Retention:** minute points kept 7 days, hourly 90 days. Trimming runs every 500 writes per key, not on a timer.

**Reading:** `readSeries` ranges are `1h`, `6h`, `24h`, `7d`, `30d`, `90d`. Default `24h`. Spans over 7 days use the hourly file. The result is averaged down to at most about 600 points. The response is `{range, bucketMs, points}`.

**Forgetting:** `forgetMetrics("server:<name>")` runs on server delete.

**Player statistics** (`routes/operations.js`, `statsFor` in `playerStats.js`) build on the minute `players` series. Not read in depth for this note.

## 6. Diagnostics, crash reports and log routes

There is **no diagnostics service and no diagnostics route** in the Node source. The closest pieces are:
- **Crash reports as a log source:** `data/logTemplates.js` lists a `crash-reports` folder (label "Crash reports") for some games. `listLogs` picks up its `.log` and `.txt` files, newest 8 per folder.
- **Captured output:** `serverLogPath(server)` is labelled "Output captured by the panel".
- **Recovery state:** `recoveryState(name)` gives `gaveUp`, `restartsInWindow`, `unresponsive` and `seenUp`. It is shown in `GET /api/server/:serverName/options`.
- **Activity events** from the crash watcher and the scheduler (section 8).

**Log reading** (`logService.js`):
- `listLogs` returns `{id, label, name, size, modified}`. The id is the first 12 hex of a SHA-1 of the lower-cased path. The route strips the path.
- Ids are resolved against `listLogs` again. A caller can never pass a path.
- `readLog` default is the last 300 lines (max 2000), read from the last 512 KB. With `since` (a byte offset) it returns only whole new lines, up to 512 KB. A `since` beyond the file size restarts from the tail with `reset: true`.
- `searchLog` scans the last 64 MB and returns up to 300 matching lines, with `partial` when the scan did not start at the file's beginning. A line only counts as a hit if it still matches after masking, so a non-admin cannot guess a hidden password one attempt at a time.
- `redactSecrets` masks values after password-style keys (`-ServerPassword`, `-password bob`, `password=`, `token:`, `api_key`, `rcon.password=`, `+password`), as double-quoted, single-quoted or bare values. The mask is `********`.
- Non-admins always get redacted output. Admins get it raw.

## 7. HTTP routes

All routes are under `/api`. `operators` is `requireOperator`. `viewers` is `requireViewer`. `admin` is `requireRole("admin")`. Each route also checks the permission in the column.

| Method and path | Mount / guard | Permission | Request | Response |
|---|---|---|---|---|
| GET `/api/operations` | dashboard, viewers | none | — | map of current operations per server |
| GET `/api/storage` | dashboard, viewers, then admin | admin | — | `getStorage()` (cache plus volumes) |
| POST `/api/settings/storage/rescan` | settings, admin | admin | — | 202 `{started: true}`, scan runs in background |
| POST `/api/settings/notifications/check-disks` | settings, admin | admin | — | `{low: [{drive, freeBytes}]}` |
| GET `/api/schedules` | operators | `schedules.view` | — | tasks the caller can see (at least one server accessible) |
| POST `/api/schedules` | operators | `schedules.manage` | task body | 200 task; 400 `{error}` |
| PUT `/api/schedules/:id` | operators | `schedules.manage` | partial task | 200 task; 400; 404 `No such schedule.` |
| DELETE `/api/schedules/:id` | operators | `schedules.manage` | — | `{success: true}`; 404 |
| POST `/api/schedules/:id/run` | operators | `schedules.manage` | — | 202 `{started: true}`; 404 |
| GET `/api/server/:serverName/logs` | operators | `server.logs` | — | list of `{id, label, name, size, modified}` |
| GET `/api/server/:serverName/logs/:id` | operators | `server.logs` | `lines`, `since`, `search` | `{lines, offset, size, reset, name, label}`; search gives `{lines, searchedBytes, partial, name}`; 404; 500 `Couldn't read that log.` |
| GET `/api/server/:serverName/options` | operators | `server.control` | — | `{autoRestart, autoStart, restartWhenUnresponsive, unresponsiveMinutes, recovery}` |
| PUT `/api/server/:serverName/options` | operators | `server.options` | booleans; `unresponsiveMinutes` 1 to 240 | same shape |
| GET `/api/metrics/system` | operators | `metrics.view` | `range` | `{range, bucketMs, points}` |
| GET `/api/server/:serverName/metrics` | operators | `metrics.view` | `range` | `{range, bucketMs, points}` |
| GET `/api/server/:serverName/player-stats` | operators | `server.players` | `days` (1 to 90, default 7) | `statsFor` output |
| GET `/api/activity` | operators | `activity.view` | `limit` (max 500), `types`, `server` | newest first; 403 `forbidden_server` |
| GET `/api/activity/search` | operators | `activity.view` | `q`, `types`, `level`, `server`, `from`, `to`, `order`, `limit`, `offset` | `{total, events, servers, types}` |
| GET `/api/activity/export` | admin | admin | `format` (`csv` or `jsonl`), `from`, `to`, `types`, `server` | attachment file |
| DELETE `/api/server/:serverName` | api, admin | admin | `{confirmName, deleteFiles}` | runs `forgetServerInSchedules`, `forgetMetrics`, `forgetPlayers` |

The `/api/server/:serverName/*` routes use `router.param` to load the server and return 404 `Server not found` when it is missing.

Starting or restarting a server through `POST /api/control/...` calls `resetRecovery`, so the crash watcher gives it a fresh set of tries.

## 8. Events and activity written

Events go to `paths.dataDir/state/activity.jsonl`. When the file passes 2 MB it is renamed to `activity.jsonl.1`, and that one is replaced on the next rotation.

From the scheduler:
- `schedule.ran` (info), `schedule.failed` (error), `schedule.skipped` (warn)
- `server.restarted.scheduled`

From the crash watcher:
- `server.crashed`, `server.hung` (warn)
- `server.unresponsive` (warn)
- `server.gave_up` (error)
- `server.recovered`, `server.restarted.auto`
- `server.restart_failed` (error)
- `server.autostarted`, `server.start_failed` (error)

From storage and notifier:
- `disk.low` (warn)

Backup events come from `backupService.js`, not read for this note.

## 9. Quirks pinned by the tests

**tests/api/schedules.test.js** (real stand-in games)
- Invalid bodies return 400 and nothing is stored. Covered: no servers, unknown server, `4am` time, unknown kind, command with no command.
- A new daily task has `nextRunAt` at 04:00 local. A disabled one has `nextRunAt` null. Deleting twice gives 404.
- Scheduled backups with `keepCount` 2 keep only two `scheduled` backups. A manual one is never trimmed.
- A restart on a stopped server says "wasn't running, so left alone". On a running one it sends shutdown, then restarts, and logs one `server.restarted.scheduled`.
- A command runs over RCON and appears in the game log.
- A one-off runs by itself, then `enabled` is false and `nextRunAt` is null.
- A one-off that was due 3 hours ago is skipped, with "panel wasn't running", and no backup is made.
- Deleting a server removes it from a schedule that also had another server.
- A moderator can read schedules but gets 403 on every change and on run. A moderator limited to another server sees none. A guest gets 403 on schedules and activity.

**tests/api/metrics.test.js** (sampling every 5 s)
- Points with players of at least 3 and `ramMB` over 10 appear, with `playersMax` and `up` 1.
- System history has `ramMB` over 100.
- An unknown range falls back to `24h`.
- A limited moderator gets 403 on a server they cannot see. A guest gets 403 on system history.
- Player stats: peak is 2, `hours` is 7 by 24, `days` is capped at 90.

**tests/api/scopedAccess.test.js** (logs, not a dedicated file)
- Moderator log access is checked, including a search that tries to guess a masked password (around line 139). Not read line by line for this note.

**tests/unit/schedule.test.js**
- `nextDaily` is strictly after the start, and honours days across a month end.
- `dueAt` counts from creation or last run. A one-off is never due after it runs.
- `decide`: 29 minutes late still runs, 31 minutes late is skipped (with the 30-minute allowance).
- `validateTask` error texts; days 0 to 6 only; seven days becomes null; warnings sorted and de-duplicated.
- Announcements: 1 to 30 messages, at most 200 characters, no line breaks, trimmed, empty ones dropped.

**tests/unit/schedulerReenable.test.js**
- A paused task switched back on counts from now and is not logged as skipped.
- Renaming a task keeps its `createdAt`.

**tests/unit/properties.schedule.test.js** (property tests with fast-check via `tests/helpers/fc.js`)
- `nextDaily` is within 8 days, on a chosen day, at the chosen time when that time exists, and the earliest such time.
- It never moves backwards as the start moves forward.
- `decide` goes wait, then run, then skip, and never back. A one-off never runs again after it has run.
- `validateTask` only throws 400 errors. Accepting its own output again changes nothing. Line breaks are never accepted in announcements.
- These are pinned for every input, not just examples.

**tests/unit/countdown.test.js**
- Warnings for `[10, 5, 1]` wait `[0, 5, 4, 1]` minutes, totalling 10.
- No countdown with no warnings, or when the server is down.
- A countdown stops if the server goes away partway.

**tests/unit/metrics.test.js**
- A minute's readings are averaged, and `playersMax` is the peak.
- A missing reading is left out of the average, not counted as 0. A minute with no memory reading has no `ramMB` key.
- A 24 h series is between 40 and 600 points, in time order, and a shorter range has fewer.
- An hourly file is written once an hour is over.
- `bucketize` keeps the peak of `playersMax`.
- `forgetMetrics` removes the history.

**tests/unit/crashPolicy.test.js**
- A server never seen online is not judged.
- Grace period before a crash is called. A blip within the grace is ignored.
- A restart gets its startup grace, then is reported recovered.
- A restart that never comes up is retried.
- Gives up after `maxRestarts` in the window, and says so once. Only restarts inside the window count.
- A running but silent server is not restarted unless `restartWhenUnresponsive` is set.

**Golden fixtures** (`tests/fixtures/golden/`, checked by `tests/helpers/golden.js`)
- `24-schedules`: an admin gets an empty list.
- `30-storage`: the response shape, with no roots, `usedRatio` null (no quota), `stale` a boolean.
- `31-metrics-system`: the system series shape.
- `19-operations` and `20-activity` also cover the shapes of the operations map and the activity feed.

**Gaps:** there is no dedicated test for storage scanning, `assertStorageHeadroom`, `checkDisks`, `readLog` or `listLogs`, and no diagnostics or crash-report test. `tests/api/storage*`, `logs*` and `diagnostic*` do not exist.

**Observations for the port:**
- The scheduler and metrics are not gated by `rustOwned()`. The crash watcher, autostart and the options route are. Check that split before moving them.
- `forgetServerInSchedules` persists on almost every call, because its condition is loose.
- `POST /api/schedules` checks that servers exist but not that the caller can access them (the route does not call `canAccessServer`). A caller with `schedules.manage` could therefore schedule against a server outside their own scope. Confirm the intended behaviour before porting.
- `docs/rust-vault/00 Plan/Stages/S6 Backups scheduler and ops.md` already exists. Its contents were not compared with this note.
- The Rust crates `gp-process/src/crash.rs` and `logs.rs` already contain a crash step function and log tail/read helpers. Their parity with the Node versions was not checked.
