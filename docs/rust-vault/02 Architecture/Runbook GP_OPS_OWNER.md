---
tags: [runbook, rust, s6]
---
# Runbook: who runs backups, the scheduler and ops (`GP_OPS_OWNER`)

Decided in [[ADR-014 Backups scheduler and ops ownership]]; same pattern as [[Runbook GP_CONTENT_OWNER]] and [[Runbook GP_PROCESS_OWNER]]. Until S9 both owners exist; **node** is the default and the fallback.

## What the flag does
| | `node` (default) | `rust` |
|---|---|---|
| Backup, restore, recompress, delete, backup settings routes | Node | `godlyd` |
| Offsite destinations (folder, S3), replication, retry (10 min) and watch (30 min) | Node | `godlyd` |
| Schedules (`/api/schedules*`) and the 15 s tick | Node | `godlyd` (`gp-sched`) |
| Logs, metrics (sampler), storage scans, disk watch, partial-backup sweep | Node | `godlyd` (`gp-ops`) |
| `GET /api/diagnostics` | not present | `godlyd` (new, admin only) |
| Pre-update backup of the Rust update flow | Node's backup service over loopback | `gp-backup` directly |
| Discord `backup` command, anything else in Node that calls `createBackup` | local | `services/opsClient.js` over `/internal/ops/*` (key `x-gp-proxy-key`) |
| Files on disk | same formats in both: backup folders and `<id>.json` records, `gp-backup.json`, `schedules.json`, `state/backup-destinations.json`, `state/replication.json`, metrics `.jsonl`, `cache/storage-usage.json` | |

Set `GP_OPS_OWNER=rust` for **both** processes. It **requires** `GP_CONTENT_OWNER=rust`, which requires `GP_PROCESS_OWNER=rust`; `godlyd` refuses to start otherwise. Under the flag Node starts none of the timers listed above and its routes for them are not forwarded. `GP_INTERNAL_PORT` (default 8767, loopback) must match.

## Turning it on
1. Servers keep running; nothing on disk is converted.
2. Start `godlyd` with all three owner flags. The log has `the ops owner is on (GP_OPS_OWNER=rust)`.
3. Restart the Node app with the same three flags.
4. Check (below).

## Checks that it is healthy
- `GET /api/diagnostics` (admin) lists owners, versions, data-folder sizes, disk free, the last run of each background task and the last crash per server.
- Make a manual backup from the server page: a 202, the progress bar moves, the archive and `<id>.json` appear in the server's backup folder, and `/api/operations` shows "backing up" meanwhile.
- A schedule's next run on the Schedules page matches Node's (local time).
- `/api/storage` answers and the storage figures fill in after the first scan (60 s after start).

## Falling back to Node
Use when `godlyd` crashes repeatedly, a backup or schedule behaves differently from Node for no reason you can see, or the daemon cannot be started.
1. Remove `GP_OPS_OWNER` (or set it to `node`) for the Node app and restart it. **Do this first.** Node now runs the scheduler, offsite timers, sampler and scans itself.
2. Stop `godlyd` or restart it without the flag.
3. Files stay valid: Rust writes the formats above, so Node reads backups, records, schedules, destinations and metrics as it always did. A backup made by Rust restores under Node and the other way round (tested with archives from the real Windows `tar.exe`).
4. A backup that was running at the moment of the switch leaves a `.partial` file; it is never listed as a backup and the next sweep (either owner) removes it.

Never leave Node on `node` while `godlyd` is still running the scheduler on `rust`: both would fire the same schedule.

## Differences from Node (fixes, on purpose)
- Restore checks free space on every target drive, not only the first.
- S3 uploads retry each part 3 times; replication status is saved after each copy.
- A skipped one-off schedule is switched off; `POST /api/schedules` checks server access.
- Spring-forward gap: a schedule at a nonexistent local time runs at the next valid minute; fall-back ambiguity runs once, at the first occurrence.

## Known gaps (accepted for S6)
- Notification delivery stays [[S7 Integrations]]; events are written to the activity feed with Node's names.
- Backup and restore use their own lock table, shared with Node through `/api/operations`; an engine start/stop and a backup on the same server are not refused by one shared lock (backup and restore take the server lock in their own table).
- Real S3 and the clean-VM runs are not exercised here: the S3 client is tested against a fake only.
