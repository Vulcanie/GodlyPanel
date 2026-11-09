---
tags: [adr]
status: accepted
---
# ADR-007 Data directory stays compatible until cutover

**Decision:** The Rust daemon reads and writes the **same data dir and JSON schemas** as the Node app until [[S9 Cutover and hardening]]. No format change ships before then.

- One owner per file at any time (listed in each stage note). The other side must not write it.
- All writes atomic (temp + fsync + rename), as `util/atomicJson.js` does.
- Unknown fields are preserved on round-trip (users hand-edit these).
- Internal paths in data files: Windows data uses `\`. Rust normalises on read and writes the platform's native form until cutover; S9 migrates to `/` everywhere with a schema version bump and a backup of the old files.
- S9 adds `schemaVersion` to every file that lacks one, with `godlyctl migrate --dry-run` and an automatic pre-migration backup.
- Downgrade path: until S9 the user can switch back to the Node build with no data conversion.
