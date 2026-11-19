---
tags: [inventory, rust]
stage: S6
---
# S6 backups and offsite copies (Node.js GodlyPanel)

Scope: services/backupService.js, services/backupDestinations.js, services/s3Client.js, the backup routes in routes/operations.js and routes/settings.js, `backup` blocks in data/backupTemplates.js and games/*.toml, and the tests listed in section 9.

Read-only pass from code and tests. Nothing was executed. Paths are under `src/server/` unless shown otherwise. Line numbers are approximate. `UNKNOWN` = not read.

## Key findings

- An archive is written by Windows `tar.exe` (bsdtar) through `util/tarZip.js`, in one of three formats: zip, `.tar.zst` or `.tar.xz`. A backup is an archive plus a JSON record beside it. The archive also holds a manifest named `gp-backup.json`.
- Backups are found by file name, not by a database. The record is optional for listing and is treated as kind "unknown" when missing.
- Scheduled runs skip when the fingerprint of the live files matches the newest backup. Manual runs never skip.
- Offsite copies are background work. A backup finishing triggers `replicateBackup`. Retries run every 10 minutes and a watch runs every 30 minutes.
- Only the local folder is trimmed by the tiered rules. Destinations use count and age only, and only after a successful copy.

---

## 1. Exported functions

### services/backupService.js

| Function | What it does |
|---|---|
| `onBackupFinished(fn)` | Registers a hook called as `fn(server, id)` after each successful backup. Hooks run without being awaited, and their errors are logged. |
| `BackupError` (class) | `code`, `status` (default 400). Routes map it to HTTP. |
| `backupRoot()` | `getConfig().backups.dir`. |
| `serverBackupDir(server)` | `<root>/<slug(name)>-<sha1(name)[0:6]>`. |
| `backupSpecsFor(server)` | Returns `{ source: "custom"|"default"|"none", specs[] }`. Each spec has `path`, `label`, `exclude`, `exists`, `isDirectory`, `leaf`, and `shared` where relevant. Resolves the template or the custom list. |
| `validateBackupPaths(list)` | Checks a custom folder list: at most 30, absolute paths, not a protected folder, unique leaf names (case-insensitive), label at most 60 chars. |
| `fingerprintOf(specs, scans?)` | SHA-1 over sorted `path|bytes|newestMtimeMs|fileCount|excludes` per spec. |
| `listBackups(server)` | One entry per archive id. Reads each record if present. Sorted newest first. |
| `backupArchivePath(server, id)` | The archive path for an id, trying `.zip`, `.tar.zst`, `.tar.xz` in that order. Id must match `^[A-Za-z0-9._-]+$`. |
| `deleteBackup(server, id)` | Removes archive and record. Logs `backup.deleted`. |
| `isBackupId(id)` | Id check used by routes. |
| `recompressBackup(server, id, {format, level})` | Rewrites one backup into another format or level in place. Returns `{ id, before, after, skipped? }`. |
| `pickRetained(list, {keepDaily, keepWeekly, keepMonthly})` | Pure function. Returns the set of ids to keep under the tiered rules. |
| `applyRetention(server)` | Applies the keep rules to the server's local backups. Returns removed ids. |
| `resolveMode(server, requested)` | `"stop"` or `"live"`. See section 4. |
| `createBackup(server, {kind, reason, mode, onReady, skipIfUnchanged})` | Takes a backup. Returns the record with `hasRecord: true`, or `{ skipped: true, reason }`. |
| `restoreBackup(server, id, {safety, onReady, allowShared, restart})` | Restores a backup over the server's folders. See section 5. |
| `backupOverview(server)` | The payload for `GET .../backups`: specs, effective settings, totals, backups. |
| `sweepPartialBackups()` | Deletes `*.partial` files older than one hour under each server folder. Runs once at panel start. |
| `propertyValue(text, key)`, `flagValue`, `optionValue` | Parsers re-exported from `util/launchOptions.js`. |
| `backupProgressVisibleTo(client, serverName)` | Live-stream filter: needs `server.backup` on that server and access to it. |

Private helpers that matter for the port: `scanSpec` (walk that skips excluded names), `makeRoomUnderLimit`, `readManifest`, `bringBackUp`, `plainFolderName`, `slug`, `stamp`.

### services/backupDestinations.js

| Function | What it does |
|---|---|
| `listDestinations()` | Saved destinations without the secret. S3 entries get `hasSecret`. |
| `saveDestination(input, id?)` | Validates and creates or updates. Writes the secret to secrets. Rejects duplicate names (case-insensitive). |
| `removeDestination(id)` | Removes the entry, its secret and its status. Copies already made stay. |
| `testDestination(idOrDraft)` | Checks a saved destination or an unsaved draft. Returns `{ ok, where, freeBytes? }`. |
| `replicationFor(server)` | Map of backup id to `[{ destinationId, name, status, at, bytes, error, attempts }]`. |
| `replicateBackup(server, id)` | Copies one backup to every enabled destination. Never throws. |
| `retryReplication()` | Tries everything not yet `ok` for all servers. Returns `{ tried, copied }`. |
| `checkDestinations({now?, staleHours?})` | Finds destinations that are behind. Logs once, reminds every 24 h, logs recovery. Never throws. |
| `backfill(destId, server)` | Copies every local backup not yet `ok`, including old ones. Returns `{ copied }`. |
| `trimDestination(d, server)` | Trims a destination by count and age, and by safety-kind counts. |
| `listRemote(destId, server)` | Lists copies found at the destination. Each has `local` set when the id is also local. |
| `fetchRemote(destId, server, id)` | Downloads a copy into the local folder, then marks it `ok`. |

### services/s3Client.js

`S3Error` (class, `status`, `code`) and `createS3Client(config)`, which returns `{ test, putFile, getFile, getText, list, remove }`.

---

## 2. On-disk layout and archive format

### Folders and names

- Root: `getConfig().backups.dir`. Blank means `<dataDir>/backups`.
- Per server: `<root>/<slug>-<hash6>`.
  - `slug(name)`: each run of non-alphanumerics becomes `-`, leading and trailing `-` trimmed, at most 40 chars, `server` if empty.
  - `hash6`: first 6 hex of `sha1(server.name)`.
- Backup id: `<slug>_<YYYYMMDD-HHMMSS>_<kind>`. The time is local, from `stamp()`.
  - Kinds written by the code: `manual`, `scheduled`, `pre-restore`, `pre-update`.
  - The kind is read from the record. The offsite copies read it from the id suffix.
- Archive: `<id>.zip`, `<id>.tar.zst`, or `<id>.tar.xz`.
- Record: `<id>.json` (JSON, pretty-printed).
- Partial: `<archive>.partial`, renamed to the final name after verify.
- Restore scratch: `<parent>/.gp-restore-<at>` (staging) and `<parent>/.gp-old-<at>-<leaf>` (replaced folder, kept until success).
- Recompress scratch: `<id>.recompress` folder, plus `<archive>.partial`.

### Archive contents

- Built with bsdtar: `-c -f <file>` plus format args.
  - zip: `--format zip --options zip:compression-level=N` (fast 1, balanced 6, max 9).
  - zstd: `--zstd --options zstd:compression-level=N` (fast 3, balanced 9, max 19).
  - xz: `--xz --options xz:compression-level=N` (fast 1, balanced 6, max 9).
- Top-level entries: `gp-backup.json` first, then each present spec's leaf (a folder or file name). Paths inside look like `Saved/world.sav`.
- Excludes: each `exclude` name becomes `--exclude "<leaf>/<name>"`. Patterns with `*` are passed as globs.
- Names are read back as windows-1252 (`listArchive`), since bsdtar writes the ANSI code page on Windows. The tests normalise `\` to `/`.
- A backup is only kept if `listArchive` shows `gp-backup.json` and at least two names. Otherwise it is discarded as `verify_failed`.

### Manifest inside the archive (`gp-backup.json`)

```
format: 1, id, server, kind, reason, createdAt (ISO UTC), mode ("stop"|"live"|"offline"),
serverWasRunning, consistent, sourceBytes, fingerprint (40 hex),
archiveFormat ("zip"|"zstd"|"xz"), archiveLevel ("fast"|"balanced"|"max"),
entries: [{ name (leaf), path (absolute source path on the PC), label, type ("dir"|"file"), exclude: [...] }]
```

The record beside the archive is this manifest plus:

- `sizeBytes`: archive size.
- `bytesBefore`: `sourceBytes`.
- `bytesAfter`: archive size.
- `durationMs`.

After a recompress, the record gets new `archiveFormat`, `archiveLevel`, `sizeBytes` and `bytesAfter`. The manifest inside the archive also gets the new format and level. `durationMs` is not updated.

### Reading and writing across Node and Rust

- A Rust reader needs: zip (with zip64), tar inside zstd, and tar inside xz. Entry names must be decoded as windows-1252.
- `entries[].path` is an absolute path on the machine that made the backup. Restore matches it, case-insensitively, against the server's current specs. It does not use the path to write.
- A record missing from the folder gives `kind: "unknown"`. Such backups are counted in size but excluded from every kind-based rule.
- For a Rust-made backup to be readable by Node, it must write the same names, the same `gp-backup.json` keys (including `format: 1`) and the same record keys.

---

## 3. Retention rules

### Local (`applyRetention`)

Inputs per server: `options.backup.*` overrides the panel-wide `config.backups.*` for each key. The rules, in order:

1. `keepCount = max(1, options.keepCount ?? config.keepCount)`.
2. `keepDays = options.keepDays ?? config.keepDays`.
3. `tiers = keepDaily, keepWeekly, keepMonthly` (each `options ?? config`).
4. `keepManual = options.keepManual ?? config.keepManual`.
5. Scheduled backups (kind `scheduled` only):
   - If any tier is above 0: keep `pickRetained(scheduled, tiers)`. Backups whose date does not parse are left alone.
   - Otherwise: keep the newest `keepCount`. If `keepDays > 0`, also remove any older than `now - keepDays`.
6. Manual backups (kind `manual`): if `keepManual > 0`, remove everything after the newest `keepManual`. Newest first. At 0, nothing is removed.
7. Safety backups (`pre-restore` and `pre-update`): always keep the newest 3 of each kind (`SAFETY_KEEP`). Not configurable.
8. Removed ids have both archive and record deleted. Failures are ignored.

### `pickRetained` (exact)

1. Sort by date, newest first. Drop items whose date is not finite.
2. The newest item is always kept.
3. For each rule, map each item to a period key, in UTC:
   - day: `YYYY-MM-DD`
   - week: the Monday of its week, as `YYYY-MM-DD`. Sunday counts as the last day of the week.
   - month: `YYYY-MM`
4. Walk the newest-first list. The first item seen in each period is that period's newest.
5. Keep the first `count` periods from that map, in the order they were seen (newest first). A count of 0 keeps none.

### Size budget (`makeRoomUnderLimit`, `options.maxTotalBytes`)

- Estimate of the new backup: the size of the newest backup, or 60% of the source bytes if there is none.
- Candidates for removal: scheduled backups, oldest first, excluding the newest backup of any kind.
- If removing every candidate still would not fit, a manual or scheduled backup is refused with `over_budget` (409) and nothing is removed.
- Otherwise remove candidates one by one until it fits.
- Safety kinds (`pre-restore`, `pre-update`) are never refused. If still over, they are made and `backup.over_budget` is logged.

### Destinations (`trimDestination`)

- `keepCount = max(1, d.keepCount ?? config.keepCount)`, `keepDays = d.keepDays ?? config.keepDays`.
- Counts across all formats together, by modified time, newest first.
- Scheduled: keep `keepCount`, and remove those older than `keepDays` (if above 0).
- Safety kinds: keep newest 3 of each.
- Manual: never removed.
- Tiered rules are not applied at destinations. See quirks.

---

## 4. Consistency

### Mode choice (`resolveMode`)

- `requested` wins, else `options.backup.mode`, else `"auto"`.
- `"stop"` or `"live"` return as given.
- `"auto"` is `"live"` when the game has a save command and an RCON port and password are set. Otherwise `"stop"`.

### Stop mode

- Only when the server was running at start (`wasRunning`).
- `stopAndWait(server)`, with `stoppedByUs = true`.
- Restarted in `finally` with `startServer` and `waitUntilOnline`. Start failures are logged as `server.start_failed`.

### Live mode

- Only when running and not stopped.
- Save command from `getSaveCommand(server)`. Known values: ARK `saveworld`, Minecraft `save-all flush`, Palworld `Save`, Rust `server.save`, Zomboid `save`. Conan returns null.
- Minecraft also gets `save-off` before the save command. `save-on` is sent in `finally`, even on failure.
- After the save command the code sleeps 5 seconds.
- If there is no save command or no RCON: `consistent = false`.
- If the save command throws: `consistent = false` and a warning is logged.
- Live mode with a save command gives `consistent: true`.
- Minecraft's `save-on` failure is logged as `backup.failed`, with a hint to type `save-on` by hand.

### Offline

- A server that was not running gives `mode: "offline"`, `serverWasRunning: false`, `consistent: true` (no save needed).

### skipUnchanged (scheduled only)

- Only when `skipIfUnchanged` is passed, `kind === "scheduled"`, and `options.skipUnchanged ?? config.skipUnchanged` is exactly `true`. The default is `true`.
- The live fingerprint is computed from the present specs. The walk skips the same excluded names as the archive.
- Compared with the fingerprint of the newest backup of any kind, from `listBackups`.
- If equal: no stop, no archive, `{ skipped: true, reason: "no changes since last backup" }`, and `backup.skipped` is logged.
- Manual and safety backups are never skipped.
- The fingerprint uses each folder's path (lower-cased), total bytes, newest mtime (ms) and file count. A change in size or mtime counts. A change that keeps all four the same does not.

---

## 5. Restore flow and safety backup

### Entry checks (`restoreBackup`)

1. The id must resolve to an archive, else `not_found` (404).
2. If running and `restart` is false: `server_running` (409). If running and `restart` is true: the server is stopped.
3. If stopped but still shutting down (`isFullyStopped` false): `server_running` (409).
4. `listArchive` must succeed, else `unreadable`.
5. `unsafeEntries(names)` must be empty, else `unsafe_archive`. Unsafe means absolute, drive-letter or `..`.
6. Read the manifest by extracting `gp-backup.json` only. Failure gives `no_manifest`.
7. For each manifest entry present in the archive:
   - Match `entry.path` to a current spec path (lower-cased, resolved).
   - No match gives `paths_changed` (400).
   - A `shared` spec without `allowShared` gives `shared_folder` (409).
   - A protected path gives `protected`.
8. No targets gives `nothing_to_restore`.
9. Free space at the first target's drive must be at least `sourceBytes * 1.1`, else `low_space` (507).

All of this runs before the server is touched.

### Replacement

1. If it was running, stop it. Failure gives `stop_failed` (500), with nothing changed.
2. Safety: unless `safety === false`, `createBackup(kind: "pre-restore", mode: "live")`. Its failure gives `safety_failed` (500), unless the error is `nothing_to_back_up` or `no_paths`, which is ignored.
3. For each target:
   - Create `<parent>/.gp-restore-<at>`.
   - Extract the entry into it.
   - Rename the current target to `<parent>/.gp-old-<at>-<leaf>`, if it exists.
   - Rename the staged entry onto the target.
   - Record the step in `done`.
4. Any failure:
   - Undo `done` in reverse: remove the new target, rename the old one back.
   - Delete scratch folders.
   - Log `backup.restore_failed`.
   - Throw `restore_failed` (500).
   - If the panel stopped the server, it is started again on the old files.
5. After success, the excluded names from the old folder are moved into the new folder if the archive does not have them. Patterns with `*` or `?`, and unsafe names, are skipped. This keeps logs and crash dumps.
6. Scratch folders are deleted.
7. If `restart` was requested, `bringBackUp` starts the server and waits for it. Otherwise the server stays stopped.
8. A server stopped by the restore is started again on failure. One that was already stopped is started only on success and only when asked.

Results: `{ restored: [targets], safetyBackup: id|null, restarted, online }`.

---

## 6. Offsite destinations

### Config shape

- Destination list: `<dataDir>/state/backup-destinations.json`, with the shape `{ destinations: [...] }`.
- Entry fields: `id` (`dest-` + 8 hex), `name` (at most 60 chars), `type` (`folder` or `s3`), `enabled` (default true), `keepCount` (1 to 3650, or null), `keepDays` (0 to 3650, or null), `since` (ms; backups made before this are not copied unless asked), `createdAt`.
- Folder: `folder: { path }`. The path must be absolute and must not be the local backup folder, inside it, or containing it.
- S3: `s3: { endpoint, region (default us-east-1), bucket, prefix (slashes trimmed), pathStyle (default true), accessKeyId }`.
  - Endpoint must start with `http://` or `https://`.
  - The secret is never in this file. It is in `secrets.json` under `destinationKeys[id]`.
- Per-destination status: `<dataDir>/state/replication.json`, keyed by `destId`, then `"<serverDirName>/<backupId>"`. Value: `{ status: "copying"|"ok"|"failed", at, bytes, error, attempts }`.
- Stale-alert state: `<dataDir>/state/backup-destination-alerts.json`, keyed by destId, value `{ at }`.

### Copy layout at a destination

- Folder: `<folder>/<serverDirName>/<id><ext>` and `<id>.json`. Writes go through `<final>.partial`, then rename.
- S3: key `[prefix, serverDirName, name].filter(Boolean).join("/")`.
- The record is copied only if the local record exists. It is copied last.
- Names are the same as the local ones, so a copy is the same file.

### Copy and retry

- `replicateBackup(server, id)`: for each enabled destination:
  - Skip if the backup is older than `since` and not in a failed state.
  - Skip if already `ok`.
  - Otherwise `copyOne`. On success it logs `backup.copied` and calls `trimDestination`.
- `copyOne`: sets `copying`, increments `attempts`, copies, sets `ok` with `bytes`, or sets `failed` with `error` and logs `backup.copy_failed`.
- Retry timer `offsite-retry`: every 10 minutes. Calls `retryReplication()`:
  - Visits all servers and enabled destinations.
  - Skips backups already `ok`, and old backups with no status.
  - Skips any with `attempts >= 50`.
  - `tried` increases by 1 per attempt (`MAX_ATTEMPTS_PER_SWEEP = 1`).
- The watch timer `offsite-watch`: every 30 minutes, and once at 90 seconds after start. Calls `checkDestinations()`:
  - A destination is behind if it has a backup, made after its `since`, older than `notifications.destinationStaleHours` (default 24), not `ok`.
  - Logs `backup.destination_stale` once, then once a day while it is still behind.
  - Logs `backup.destination_recovered` when it catches up.
- `backfill` and `retryReplication` do not call `trimDestination`.

### Folder and S3 behaviour

- Folder: `test` creates the folder, writes a random probe file, removes it, and reports free space from `statfs`. A failure is `unreachable` (502) or `not_writable` (502).
- S3 signing: AWS Signature V4. Service `s3`, region from config (default `us-east-1`).
  - Signed headers: `host`, `x-amz-content-sha256` (SHA-256 of the real payload, or of empty for GET and DELETE), `x-amz-date`, and any extra headers (such as `content-type`).
  - Canonical query: keys sorted, each encoded RFC 3986 (`!'()*` also escaped).
  - Path style: `https://<endpoint host>/<bucket>/<key>`. Virtual style: `https://<bucket>.<host>/<key>`.
- S3 put:
  - Up to 16 MiB: one PUT, body read fully into memory.
  - Larger: multipart. POST `?uploads`, then parts of 16 MiB each with `partNumber` and `uploadId`, collecting the `ETag` header. Then POST `?uploadId` with the `CompleteMultipartUpload` XML.
  - On any failure after start, DELETE `?uploadId` is sent (errors ignored), and the error is rethrown.
  - No per-part retry.
- S3 get: a GET streamed into a file. No retry.
- S3 list: `list-type=2`, `prefix`, continuation tokens until `IsTruncated` is false.
- S3 delete: 404 is treated as success.
- Timeout: 10 minutes per request.
- Error text: `"<what> failed (<status> <code>: <message>)."` with hints for `SignatureDoesNotMatch`, `InvalidAccessKeyId`, `NoSuchBucket`, and 403. Unreachable hosts give `Couldn't reach <host>: <code>`.
- There are no retries inside the S3 client. Retries come from the replication timers.

### Fetch and list

- `listRemote`: lists the `<serverDirName>` folder at the destination. Each result has `id`, `format`, `kind` (from the id suffix), `sizeBytes`, `modified`, `hasRecord`, `local`.
- `fetchRemote`: refuses if the id is already local (`already_local`, 409). Downloads the archive to `<archive>.partial`, renames it, downloads the record if present, then sets the status to `ok`.

---

## 7. HTTP routes

Server routes are in `routes/operations.js`, mounted under `/api`. Each needs the named permission and a valid `:serverName`. Errors are `{ error, code }`. Unknown server gives 404.

| Method and path | Permission | Request | Response |
|---|---|---|---|
| GET `/server/:serverName/backups` | `server.backup` | none | 200: `backupOverview` fields plus `replication` (map) and `destinations` (`[{id, name, type, enabled}]`). |
| POST `/server/:serverName/backups` | `server.backup` | `{ mode?: "stop"|"live", reason? }` | 202 with `runDetached`'s start record. 409 `server_busy` if an operation is running. 400 for a bad mode. `kind` is always `manual` here. |
| POST `/server/:serverName/backups` (system) | `server.backup` and system actor | `{ kind: "pre-update" }` | 200 `{ backup }`, waited for. Only for the system actor `godlypanel-system`. |
| POST `/server/:serverName/backups/recompress` | `server.backup` | `{ format, level, ids? }` (`ids` up to 200 valid ids) | 202 with start record. 400 `bad_format`, `bad_level`, `bad_ids`, `bad_id`, checked before work starts. Reports `backup.recompress_done`. |
| GET `/server/:serverName/backups/offsite/:destId` | `server.backup` | none | 200 `{ backups: listRemote }`. |
| POST `/server/:serverName/backups/offsite/:destId/sync` | `server.backup` | none | 200 `{ copied }`. |
| POST `/server/:serverName/backups/offsite/:destId/:id/fetch` | `backup.restore` | none | 200 `{ id }`. 409 `already_local`, 404 `not_found`, 502 `download_failed`. |
| DELETE `/server/:serverName/backups/:id` | `backup.delete` | none | 200 `{ success: true }`. 404 `not_found`, 400 `bad_id`. |
| POST `/server/:serverName/backups/:id/restore` | `backup.restore` | `{ safety?: bool (default true), confirm?: true, confirmName?: string, restart?: bool, allowShared?: bool, wait?: true }` | 202 with start record. 400 `confirm_mismatch`: with safety, needs `confirm: true` or `confirmName`; without safety, needs `confirmName` equal to the server name. System actor with `wait: true` returns 200 `{ restored }`. |
| PUT `/server/:serverName/backups/settings` | `backup.settings` | any of: `paths` (list or null), `mode`, `keepCount`, `keepDays`, `keepDaily`, `keepWeekly`, `keepMonthly`, `keepManual`, `skipUnchanged`, `beforeUpdate`, `format`, `level`, `maxTotalBytes` | 200 with `backupOverview`. 400 `bad_mode`, `bad_format`, `bad_level`, `bad_number`, `bad_bool`, `bad_paths`. |

Settings-level limits (`PUT .../backups/settings`):

- `keepCount`: 1 to 3650.
- `keepDays`, `keepDaily`, `keepWeekly`, `keepMonthly`: 0 to 3650.
- `keepManual`: 0 to 500.
- `maxTotalBytes`: 1,000,000 to 10,000,000,000,000.
- `null` on any of these returns it to the panel-wide setting.

Destination routes (`routes/settings.js`, mounted under `/api/settings`, administrator only per the tests):

| Method and path | Request | Response |
|---|---|---|
| GET `/backup-destinations` | none | 200 `{ destinations }`, without secrets. |
| POST `/backup-destinations` | destination body, with `s3.secretAccessKey` for S3 | 201 saved entry. 400 with `code`: `bad_type`, `bad_name`, `bad_path`, `same_place`, `bad_endpoint`, `bad_bucket`, `bad_key`, `bad_number`, `name_taken`. |
| POST `/backup-destinations/test` | a draft, or `{ id }` alone to test a saved one | 200 `{ ok, where, freeBytes? }`. 502 `unreachable`, `not_writable`. S3 failures come back as 400 with the message. |
| POST `/backup-destinations/retry` | none | 200 `{ tried, copied }`. |
| POST `/backup-destinations/check` | none | 200 `{ behind: [...] }`. |
| PUT `/backup-destinations/:id` | partial body | 200 saved entry. 404 `not_found`. |
| DELETE `/backup-destinations/:id` | none | 200 `{ success: true }`. |

---

## 8. Events and activity written

### Activity log (`logActivity`)

- `backup.completed`: "Backup of <server> finished (<MB>, <kind>[, copied while running])." Data: `id`, `kind`, `sizeBytes`.
- `backup.failed`: error, with `kind`. Also used for a failed `save-on`.
- `backup.skipped`: "Skipped the scheduled backup of <server>: no changes since the last backup."
- `backup.deleted`.
- `backup.recompressed`, `backup.recompress_done`.
- `backup.trimmed`: "Removed backup <id> to stay within the size limit."
- `backup.over_budget` (warn): safety backup made over the limit.
- `backup.restored`: "Restored <server> from backup <id>[ and started it again | , but it has not come back online]." Data: `id`, `safetyBackup`, `restarted`, `online`.
- `backup.restore_failed` (error).
- `backup.restart_failed` (error).
- `backup.copied`, `backup.copy_failed` (warn).
- `backup.fetched`.
- `backup.destination_stale` (warn), `backup.destination_recovered` (info).
- `server.start_failed` (error), when a server stopped for backup cannot be started.

### Live stream (SSE)

- `backup_progress` with `serverName`, `phase`, `detail`. Visible only to clients with `server.backup` on that server.
- Backup phases: `checking`, `stopping`, `saving`, `copying`, `verifying`, `starting`, `done`.
- Restore phases: `checking`, `stopping`, `safety-backup`, `restoring`, `starting`, `done`.

---

## 9. Tests and what they pin

### tests/api/backups.test.js (Conan stand-in server, `Fake Backup`)

- Default source for Conan is `Saved`, excluding `Logs` and `Crashes`. Save command unavailable, so the effective mode is `stop`.
- A stopped server gives a zip with `gp-backup.json`, `Saved/world.sav`, `Saved/Config/settings.ini`, and no `Logs`. The record sits beside it, with `bytesBefore`, and no `.partial` remains.
- Restore needs `confirmName`. A bad confirm gives `confirm_mismatch` and changes nothing. The safety copy has kind `pre-restore`. The `.gp-` leftovers are removed.
- A restore with `safety: false` puts the newer world back.
- zstd: `format` and `level` settings work. The file ends `.tar.zst`. The record gets `archiveFormat: "zstd"`, `archiveLevel: "fast"`, and `format` stays 1. A restore is byte-identical. Bad formats `rar`, `__proto__`, `7`, and `["zip"]` give `bad_format`. `ultra` gives `bad_level`. `null` resets.
- Recompress zip to zstd in place: the zip is removed and the `.tar.zst` is written. Kind stays `manual`. A restore with `safety: false` is byte-identical.
- Recompress refusals run before any work: each bad format, level, ids value, or bad id, with the expected code. Nothing is touched.
- Keep settings: `keepManual: 500` is accepted, `501` refused. `keepDaily: -1`, `keepWeekly: 1.5` refused as `bad_number`. `skipUnchanged: "yes"` refused as `bad_bool`.
- Live stop: the stop is logged as `rcon: Shutdown`. Operations show `backing up`. The newest backup has `mode: "stop"`, `consistent: true`.
- Restore while running gives 409 `server_running`.
- Restart and use this backup:
  - Without a confirm, `confirm_mismatch`. `safety: false` with `confirm: true` is refused, since it needs the name.
  - With restart, the server is stopped once, the backup is put back, the server starts again. The `Logs/game.log` survives the folder replacement. A pre-restore safety backup is made. The activity message says "started it again".
  - Without restart, a stopped server stays stopped. With restart, it starts.
  - `paths_changed` refusal leaves the server running. Test resets paths after.
  - Windows only: a process holding the folder makes the replacement fail. The old files are restored, the server starts again, `backup.restore_failed` is logged, and no `.gp-` leftovers remain.
- Live copy (`mode: "live"`): server stays online, `consistent: false`.
- A second action while one is running gives 409 `server_busy`.
- Delete: unknown id 404. `..%2F..%2Fservers` and `a%5Cb` give 400.
- Custom folders:
  - Refused: relative path, `%SystemRoot%`, a drive root, `%USERPROFILE%`, duplicate leaf names, and a non-list.
  - Custom folder is backed up with its label. `source` is `custom`. `paths: null` goes back to default.
- No folders: `needsSetup: true`, backup gives 400 `no_paths`.
- Low space: `minFreeGB` set huge gives 507 `low_space`, before the server is touched.
- Roles: a moderator can take backups, but gets 403 for restore, delete and settings. A moderator limited to other servers gets 403 `forbidden_server`. A guest gets 403 on backups and recompress. Moderator gets status without `serverPassword`. Moderator gets 403 for `/api/users`, `/api/settings` and `/api/config`.

### tests/api/backupExclusions.test.js (modded Minecraft `Modded MC`)

- The World spec lists `*DistantHorizons*` as an exclude.
- The archive, listed with `tar.exe`, contains `level.dat`, `overworld/region/r.0.0.mca`, `data/chunky.dat`, `server.properties`, and no name matching `DistantHorizons` at any depth.
- Quirk: the test's `tar.exe` fallback path is `"C:\Windows"`, which JS reads as `C:Windows` if `SystemRoot` is unset.

### tests/api/backupSkip.test.js (`Fake Backup`)

- A manual backup records a 40-hex fingerprint.
- A scheduled run after it with no changes: message `no changes since last backup, skipped`, no new archive, no stop, still online. `backup.skipped` message is exact.
- A manual backup with `mode: "live"` is never skipped.
- A changed world gives a scheduled backup, message `Fake Backup: backed up`, and a fingerprint in the record.
- `skipUnchanged: false` makes a scheduled run back up even when unchanged.

### tests/api/backupArk.test.js (ARK, three maps in one install)

- `optionValue` finds `AltSaveDirectoryName` between `?` marks and at the end. It does not match a similar name, nor an empty string.
- Each map's world spec is `ShooterGame/Saved/<AltSaveDirectoryName>`. Two servers do not share a folder.
- Existing specs for Ragnarok are exactly `ClusterStorage`, `ShooterGame/Saved/Config/WindowsServer`, `ShooterGame/Saved/RagnarokSave`.
- With no option, the world spec falls back to `ShooterGame/Saved/SavedArks`.

### tests/api/backupMinecraft.test.js (Minecraft)

- `propertyValue`: ignores comments and spaces, handles CRLF, and handles values containing `=`. Missing key gives null. A commented-out key is ignored.
- World folder follows `level-name`, with `_nether` and `_the_end` beside it.
- No setting or no file gives `world`.
- `level-name` values with `..\..\Windows` or `../elsewhere` fall back to `world`, under the server's own folder.
- Live backup on Minecraft sends, in order, `save-off`, `save-all flush`, `save-on`. The server is never stopped. `consistent: true`.

### tests/api/offsite.test.js (`Fake Offsite`, keepCount 2 locally)

- No destinations at start.
- Validation errors: empty name, relative path (`full folder path`), folder inside local backups (`same_place`), S3 endpoint without `https://`, empty bucket, missing secret, unknown type (400).
- Test before save: folder test creates and cleans up its probe. Wrong S3 secret gives `access key and secret`. Unreachable endpoint gives `Couldn't reach`. Nothing is saved on a test.
- Folder destination: 201. Duplicate name (case-insensitive) gives `name_taken`.
- Each backup is copied as `<id>.zip` and `<id>.json` in `<shelf>/<serverDirName>/`, status `ok`. No `.partial`.
- A destination created later copies nothing until `sync`, which returns `copied` equal to the existing count.
- Listing shows `local`. After deleting the local backup, it shows `local: false`. Fetch brings it back with its record. A second fetch gives `already_local`. Restore from it gives the expected world.
- `..%5Cx` fetch does not return 200.
- Destination `keepCount: 3` keeps 3 scheduled copies while 2 remain locally. Manual copies are never trimmed.
- Disabled destination: no copy. Removing one leaves its copies.
- S3:
  - `prefix: "/vault/"` is saved as `vault`. Response has `hasSecret: true`.
  - The secret does not appear in GET responses, `/api/settings`, or the state file. It is in `secrets.json` under `destinationKeys`.
  - Copies land at `vault/<serverDirName>/<id>.zip` and `.json`, with matching size.
  - A failed upload (`failNext`) gives `failed` with `InternalError` or 500, and the backup still succeeds. A retry copies it, and a second retry gives `tried: 0`.
  - Listing and fetching from the bucket works.
  - A changed secret fails the test with `access key and secret`. Restoring the secret passes.
  - Guest gets 403 on all destination routes.
- Quirks: `assert.equal(wrong.status, 400 === wrong.status ? 400 : wrong.status)` is a tautology. `assert.ok(s3.requests.every(... || true))` is always true.

### tests/unit/s3Client.test.js

- Good credentials pass. Wrong secret gives `SignatureDoesNotMatch` with the hint. Wrong key gives `InvalidAccessKeyId`. Wrong bucket gives `NoSuchBucket`.
- Unreachable `127.0.0.1:1` gives `Couldn't reach 127.0.0.1:1`.
- Small file (50 KB) uploads as one part. Key with spaces and parentheses encodes correctly, and download is identical.
- 40 MiB + 123 bytes uploads in 3 parts, identical on download, no open upload left.
- A part 1 failure rejects with `Uploading part 1`. The object is absent and no upload stays open.
- Listing pages through `continuation-token` and honours the prefix. An empty prefix returns no items.
- Delete is idempotent. Download of a missing key gives `NoSuchKey`.
- Path style off: request goes to `backups.<host>`. Path style on: `<host>/backups`.

### tests/unit/backupFormat.test.js

- `.zip` and `.tar.zst` listed side by side with format and level. A `.partial` is never listed.
- Same stem in zip and zstd: one entry.
- Retention with alternating formats keeps the newest 2 across both, and removes their records.
- Delete a `.tar.zst` backup and its record. Unknown id gives `not_found` (404).
- `backupArchivePath("../x")` gives `bad_id`. Missing id gives null. A `.tar.zst` is found by id.
- Folder destination with `.zip` and `.tar.xz` copies: trimming keeps newest 2 across formats.
- Recompress zip to zstd: old zip removed, record updated (`archiveFormat`, `archiveLevel`, `sizeBytes`, `bytesAfter`), and `bytesBefore` and `fingerprint` kept. Manifest inside the archive also says zstd.
- Same format and level: skipped, file untouched.
- Corrupt archive: recompress rejects, old garbage file kept, no `.partial` or `.recompress` left.
- Unknown formats (`rar`, `__proto__`, array), unknown levels (`ultra`, undefined), unknown id, and unsafe id each give their code.

### tests/unit/backupRetention.test.js

- `keepCount: 2` keeps the newest 2 of 4 scheduled backups.
- Stored `keepCount: 0` still keeps 1.
- A destination with `keepCount: 0` is refused with `bad_number`.
- Tiered rules on 30 scheduled backups (March 2 to 31, 2026) with `keepDaily: 7`, `keepWeekly: 4`, `keepMonthly: 3` keep 9: March 15, 22, and 25 to 31. 21 are removed with their records. The manual backup from January is kept.
- `keepManual: 2` keeps the newest 2 manual backups. Unset keeps all.
- `pickRetained`:
  - Newest of each recent day, week and month.
  - Only the newest of two backups on the same day.
  - All zero keeps only the newest.
  - Months: `keepMonthly: 2` gives the newest of February and March.
  - Unparseable dates are ignored. An empty list gives an empty set.

### tests/unit/subsistenceBackup.test.js

- Subsistence's template finds `UDKGame/SaveData` and `UDKGame/Config` when the server runs from the game root.
- Also finds them from `Binaries/Win64` via the `../../` entries.
- Never picks two folders with the same leaf name.

---

## 10. Quirks and edge cases

- Local listing: a backup without a record is `kind: "unknown"`. It is not removed by any kind rule, and only counts in the size budget.
- Retention and the tiered rules use the record's kind locally, but the id suffix at destinations. A backup with a different id suffix is "unknown" there.
- The keep-count floor is 1 locally and at destinations. A stored 0 is clamped, not refused, locally.
- Tiered rules apply only to local scheduled backups. Destinations do not use them.
- Destination trimming runs only after a successful `replicateBackup`. It does not run after `retryReplication` or `backfill`.
- `listBackups` returns the first archive it finds for an id. Which one is first depends on directory order.
- `recompressBackup` only runs with the server lock held. It does not check it.
- Recompress with an existing record keeps its `durationMs`.
- `makeRoomUnderLimit` removes scheduled backups before checking the room for the new one, so a failure after removal still costs those backups.
- The safety-kind limit of 3 is hard-coded. It is not in the settings.
- `restoreBackup` checks space for `sourceBytes * 1.1` at the first target's drive only.
- The restore's carry-over of excluded names runs only for `dir` entries. Patterns (`*`, `?`) are not carried over.
- The S3 client reads each small file fully into memory before the upload.
- No S3 retries inside the client. A failed part aborts the whole upload.
- `sweepPartialBackups` only removes `.partial` files older than one hour. A fresh `.partial` from a crash is left until then.
- Statuses are changed in memory by `setStatus` and written to `replication.json` only at the end of a batch (`replicateBackup`, `retryReplication`, `backfill`, `fetchRemote`). A crash mid-batch loses the statuses set since the last write, though the copies already made stay at the destination.
- Destination `test` with `{ id }` alone is treated as a saved one. Any other body is a draft.
- The fingerprint ignores changes that keep bytes, newest mtime and file count the same.

---

## 11. Config defaults that matter for the port

`configSchema.js` (`backups`):

- `dir: ""` (means `<dataDir>/backups`)
- `format: "zip"`, `level: "balanced"`
- `keepCount: 10`, `keepDays: 0`
- `keepDaily: 0`, `keepWeekly: 0`, `keepMonthly: 0`
- `keepManual: 0`
- `skipUnchanged: true`, `beforeUpdate: true`
- `minFreeGB: 2`

`notifications.destinationStaleHours: 24`.

`serverOptions.js` (`backup`, per server, all null unless set): `paths`, `mode: "auto"`, `keep*`, `skipUnchanged`, `beforeUpdate`, `format`, `level`, `maxTotalBytes`.

Pack and template paths:

- `data/backupTemplates.js`: per-game templates with `base` values `working`, `install`, `flag` (`-savedir`, `-UserDataFolder=`), `option` (ARK's `AltSaveDirectoryName`), `property` (Minecraft's `level-name`), and `abs` (`%ENV%` paths). Each entry can have `exclude`. Minecraft modpacks also exclude `*DistantHorizons*`.
- `games/*.toml`: 82 of 87 packs have one or more `[[backup]]` blocks. Each block has `path` (relative to the install, under `layout_root`) or `from_property` (`file`, `key`, `default`, optional `suffix`), plus `label` and `exclude`. Converted by `packTemplate.js` `backupFromPack` into base `install` entries. Validated in `packs.js`.

Permissions (`data/permissionCatalog.js`): `server.backup`, `backup.restore`, `backup.delete`, `backup.settings`. The role `backups` group gets all four.

Other callers of `createBackup`:

- `scheduler.js:109`: `kind: "scheduled"`, `skipIfUnchanged: true`, mode from the task.
- `discordCommands.js:148`: `kind: "manual"`.
- `updateSafety.js:44`: `kind: "pre-update"`, mode live. Also `restoreBackup` for rollback.
- `routes/operations.js`: manual route and the system-actor pre-update route.

UNKNOWN: the bodies of `runDetached` and `runOperation` in `serverOps.js`, beyond the start record and the `server_busy` error.
