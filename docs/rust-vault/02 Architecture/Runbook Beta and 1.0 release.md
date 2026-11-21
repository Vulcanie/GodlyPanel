---
tags: [runbook, rust, release]
---
# Runbook: beta period and the 1.0 release

The S9 exit criterion "beta ran at least 2 weeks with no data-loss or orphan-process bugs open" is calendar time with real users; it starts when the first beta is published. See [[S9 Cutover and hardening]].

## Publish a beta
1. Finish the mass checklist items that block a beta: Windows and Linux VM smoke runs (`shell.yml`), a packaged self-update test, the real-guild Discord check.
2. Tag `v1.0.0-beta.1` and push the tag (the user does this). `release.yml` publishes it as a **prerelease** (the tag contains `-`).
3. Installed apps look at the latest non-prerelease, so they do **not** move to a beta by themselves. Beta users install the beta package by hand; their data is migrated by `godlyctl migrate` (a backup is taken first; downgrade steps are in `docs/UPGRADING_TO_1_0.md`).
4. Ask beta users to report: lost or changed data, servers left running after the panel stopped or crashed, a failed update or rollback.

## While it runs (record here)
| Date | Beta | Users | Data-loss bugs open | Orphan-process bugs open | Notes |
|---|---|---|---|---|---|
| | | | | | |

## Exit
- 14 days after the last beta that changed behaviour, both bug columns are 0.
- Security findings are fixed or accepted in writing (S9 note, "Security review").
- Tag `v1.0.0`; set S9 status to `done`; mark the Task Board; then S10.
