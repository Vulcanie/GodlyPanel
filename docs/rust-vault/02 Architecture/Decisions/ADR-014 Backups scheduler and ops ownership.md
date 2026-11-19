---
tags: [adr, rust, backups, scheduler]
status: accepted
stage: S6
---
# ADR-014 Backups, scheduler and ops ownership

## Problem
S6 moves everything that copies, schedules or measures a server: backups and restore, offsite copies, the scheduler, storage figures, metrics history and log reading. Node still calls these from Discord commands and its own update flow, and Rust (S5) calls Node's backup service for the pre-update backup. Existing backups on disk were written by Windows `tar.exe` and must restore under Rust, and the reverse.

## Decision
1. **One flag, `GP_OPS_OWNER=rust`** (needs `GP_CONTENT_OWNER=rust`, which needs `GP_PROCESS_OWNER=rust`). With it `godlyd` answers the backup, offsite-destination, schedule, log, metrics, storage and disk-check routes (list in [[S6 Backups scheduler and ops]]) and runs the background work: scheduler tick (15 s), offsite retry (10 min) and watch (30 min), metrics sampler, storage scans, disk watch, partial-backup sweep. Node under the flag starts none of those timers and answers none of those routes (the proxy does not forward them). Default `node` until the stage exits; fallback is the runbook ([[Runbook GP_OPS_OWNER]]).
2. **Node stays a client** through one `opsClient.js` over the loopback API (`/internal/ops/*`, ADR-010 key) for what it still owns: the Discord `backup` command, and anything else that calls `createBackup`. Rust's update flow stops calling Node: `gp-install::BackupClient` gets a real implementation on `gp-backup`.
3. **Backup format is unchanged** (ADR-007): same folder names (`<slug>-<sha1[0:6]>`), ids (`<slug>_<YYYYMMDD-HHMMSS>_<kind>`), `<id>.json` record keys, `gp-backup.json` manifest keys (`format: 1`), `.partial` rename, three archive formats. A Rust-made backup restores under Node and a Node-made one under Rust; both directions are tested with fixtures made by the real Windows `tar.exe`.
4. **Archives.** Zip is written and read by `zip` (deflate, zip64). `.tar.zst` and `.tar.xz` are written and read through `zstd` and `xz2` (C libraries, built from source), behind a default feature `native-compression`; without it (the local Linux cross-check, like `tls`) those two formats are refused at run time with a clear error and zip still works. Levels map as Node's: zip 1/6/9, zstd 3/9/19, xz 1/6/9. Entry names are read as UTF-8 when the zip flag says so and as windows-1252 otherwise (what bsdtar wrote on Windows); names written by Rust are UTF-8 with the flag set. Reads go through the same entry checks as `gp-archive` (name, links, count, size, ratio).
5. **Consistency** follows Node exactly: `auto` is live when the pack has a save command and RCON, else stop; Minecraft `save-off`/`save-on` around the copy with `save-on` always sent; 5 s settle after the save command; `consistent:false` when the save fails or there is no RCON; `skipUnchanged` for scheduled runs only. The engine is reached through two small traits (`ServerGate`, `Rcon`) so tests use fakes.
6. **Restore** keeps Node's order: all checks before touching the server, stop, `pre-restore` safety backup, stage, swap with `.gp-old-*` kept until success, rollback in reverse on any failure, excluded names carried over, restart only when asked. Checks and error codes are the same. Space check is made for every target's drive, not only the first (fix).
7. **Offsite.** Folder and S3 destinations, same layout, same `state/backup-destinations.json`, `state/replication.json`, `state/backup-destination-alerts.json` and the secret in `secrets.json` under `destinationKeys[id]` (the file is shared; unknown keys are kept). S3 is a small SigV4 client on `reqwest` (not `gp-net`: LAN and `http://` endpoints such as MinIO are allowed, as today) with streaming uploads (single PUT up to 16 MiB, multipart above), no whole-file reads, and bounded per-part retry (fix). Replication status is written after each copy, not only at the end of a batch (fix).
8. **Scheduler** (`gp-sched`) keeps `schedules.json` (`schemaVersion 1`) and Node's semantics: local-time daily/interval/once, 15 s tick, run if at most 30 min late else skip, no backlog, interval counted from the last completion. Time goes through a `Clock` and a `Zone` trait, so tests use a fake clock and fixed zones (including DST changes); production zone is the machine's (`chrono` `Local`). Fixes: a skipped one-off is switched off; `POST /api/schedules` checks server access; a nonexistent local time on a spring-forward day runs at the next valid minute and an ambiguous fall-back time runs once (first occurrence). Task kinds backup, restart, update, command, announce call the engine, `gp-backup`, the update service and RCON through traits.
9. **Ops** (`gp-ops`): storage scan (same roots, same 2,000,000-entry cap, symlinks not followed, cache file `cache/storage-usage.json`), metrics (same files and retention: minute 7 d, hourly 90 d, `.jsonl`), log listing/reading/search with redaction (ids are the same SHA-1 prefix; callers never pass a path), disk-low check. Diagnostics: a new admin-only `GET /api/diagnostics` (versions, owners, data folder sizes, disk free, timers' last run, last crash per server); it is new, so it is not a parity route.
10. **Quirks kept (pinned by tests):** record-less backups are `unknown` and exempt from kind rules; safety kinds keep the newest 3 of each; destinations trim by count/age only; tiered rules local only; interval drift by run duration.
11. **Notifications:** every event is an activity entry through the S4 feed (names as in Node); delivery stays S7.

## Alternatives rejected
- **`aws-sdk-s3`** (named in the original scope): large dependency tree, forces its own HTTP stack and credential chain; our ~200-line SigV4 client is already tested in Node and is easy to fake.
- **Pure-Rust zstd/xz writers:** the encoders are immature (ruzstd only does the fastest level), which would silently change archive sizes.
- **Shell out to `tar.exe`/`tar`:** the thing ADR-013 removed.
- **A cron library:** schedules are daily/interval/once in local time; cron syntax would be a new feature (frozen, D-03).

## Consequences
- New crates `gp-backup`, `gp-sched`, `gp-ops`; `gp-api` gains `ops_routes/`; `godlyd` gains the flag and the background tasks.
- C is compiled for zstd and xz (as for rustls' ring); on Linux CI and the user's machines this works, on this machine the Linux cross check runs without `native-compression`.
- DST and time-zone behaviour is covered by tests with fixed zones (R-08).
