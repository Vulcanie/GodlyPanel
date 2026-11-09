---
tags: [stage, rust]
stage: S6
size: L
depends: [S4]
status: not-started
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
