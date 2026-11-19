---
tags: [stage, rust]
stage: S6
size: L
depends: [S4]
status: done-in-code
---
# S6 Backups, scheduler and ops

**Goal:** Backups (local + S3), restore, retention, scheduler, notifications of ops events, storage stats, health/diagnostics.

## Scope
- `gp-backup`: zip/tar create with exclusions per pack `backup.paths`, consistent-snapshot hooks (save-all via RCON before backup), restore with pre-restore safety backup, retention, S3 upload/download/list (aws-sdk-s3), integrity checks, `fakeS3` tests.
- Scheduler (`scheduler.js`): cron-like tasks (restart, backup, command, update) with persisted state; missed-run policy; `tickScheduler` becomes a tokio interval task.
- Storage service, disk usage, resource stats history, panel diagnostics, crash reports, log viewer routes.
- Notifications fan-out hooks (delivery in [[S7 Integrations]]).

## Exit criteria
- Backup/restore/scheduler API tests pass on Rust; restore of a Node-made backup and vice versa.
- Property tests on retention logic; scheduler time-travel tests with a fake clock.

## Risks
Backup format compatibility, DST/timezone bugs in scheduler. [[Risk Register]] R-08.

## Result (done in code)
Decisions in [[ADR-014 Backups scheduler and ops ownership]]; handover and fallback in [[Runbook GP_OPS_OWNER]]; briefs in [[S6 wave briefs]]; inventory in [[S6 backups and offsite]] and [[S6 scheduler and ops]]. Flag: `GP_OPS_OWNER=rust` (needs the content and process owners), default `node`.

| Piece | Where | Evidence |
|---|---|---|
| Backups: records, layout, retention, listing, create, restore, recompress, overview, settings | `gp-backup` | 109 unit tests, property tests on retention, `node_records`, `node_compat_roundtrip`, `restore_service`, `futures_are_send` |
| Archives: zip, `.tar.zst`, `.tar.xz` | `gp-backup::archive` | `archive_formats`, `bsdtar_compat` (fixtures made by the real Windows `tar.exe`, read by Rust; Rust archives read back) |
| Offsite: folder and S3 (own SigV4 client), replication | `gp-backup::{s3,destinations,replication}` | `s3_fake` (14), `replication` (14) |
| Scheduler: daily, interval, once, fake clock, DST zones | `gp-sched` | 62 tests (spring-forward gap, fall-back ambiguity, no backlog, 30 min late rule) |
| Storage, metrics, logs, disk watch | `gp-ops` | 49 tests |
| Routes and runtime | `gp-api::ops_routes`, `godlyd` | route tests `ops_backups_routes`, `ops_schedules_routes`; `GET /api/diagnostics` (new, admin) |
| Node side | `opsClient.js`, gating in `index.js`, `/api/operations` refresh, destinations and storage cache re-read under the flag | Node suites below |

Test runs on this machine:
- Rust workspace: `cargo fmt`, `cargo clippy --workspace --all-targets -D warnings`, `cargo test --workspace` clean; `cargo check --no-default-features --target x86_64-unknown-linux-gnu --all-targets` clean for gp-backup, gp-sched, gp-ops, gp-api.
- Node API suites against Rust (`GP_TARGET=rust` with all three owner flags and `GP_OPS_OWNER=rust`): the backup suites (`backups`, `backupExclusions`, `backupSkip`, `backupArk`, `backupMinecraft`), `offsite`, `schedules`, `metrics`, `scopedAccess`, `network`, `serverLocations`, `updateSafety` pass. A full run of all API files (minus `selfUpdate`, `signedUpdates`, which hang) at concurrency 4 had 7 failures: 4 in `updateSafety` (pass alone, 20/20, so a load timeout), 3 real ones in `network` and `serverLocations` that were fixed afterwards and re-run green.
- The same suites with no flags (Node owner) are the regression check; result in the log below.

## Fixes over Node (ADR-014, tested)
Space check on every restore drive; S3 per-part retry; replication status saved after each copy; skipped one-off schedule switched off; `POST /api/schedules` checks server access; DST gap and ambiguity rules; new `GET /api/diagnostics`.

## Deviations and things found
- Backup and restore keep their lock table beside the engine's (merged into the snapshot so Node's `/api/operations` shows them); an engine start/stop and a backup on one server are not refused by one lock.
- Under the flag Node's `/api/operations` refreshes its mirror of the daemon before answering (a job started a moment ago was invisible for a few seconds).
- Node's destination list and storage cache are re-read from the files the daemon writes; the overview shows `null` for unset per-server settings, as Node.
- Server to game template mapping: `type` plus `updateAppId` (ARK ASA/ASE, `rune` to dragonwilds, `Palword`, `minecraft` to `minecraft-modpack`), as `templateOfServer`.
- The Node exporter leaves unnamed text files unscrubbed (found while reading it); not changed here, for the Rust exporter if it is ever in scope.

## Left for the user's machines
- Real S3 (AWS, MinIO, Backblaze): the S3 client is only tested against a fake.
- Clean-VM runs: S5 five-game install (`scripts/smoke-install.mjs`), the S4 24 h soak, the five-game real smoke, and one exercise of the fallback runbooks (`GP_OPS_OWNER` included).
- A real Linux run of `gp-backup` with `native-compression` (zstd, xz) and of the scheduler in a non-UTC zone: here only a no-default-features cross check was possible.
- A restore of a Node-made backup from a real, long-lived install (fixtures are made by Node and `tar.exe`, not taken from a user's data).
