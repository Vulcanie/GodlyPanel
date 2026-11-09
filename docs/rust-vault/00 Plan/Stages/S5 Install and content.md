---
tags: [stage, rust]
stage: S5
size: XL
depends: [S4]
status: not-started
---
# S5 Install and content

**Goal:** Everything that gets files onto disk: SteamCMD installs/updates, uploads, web/zip installs, mod sources, server creation, file manager.

## Scope
- `gp-install`: SteamCMD driver (progress parsing, retry, validate), server creation jobs, update flow (`updateService`, `autoUpdateService`, build tracker), Java provisioning, VC redist (Windows).
- Archive handling: zip/tar/gz (+7z/rar via external tools); zip-slip and bomb protection; port `zipInstall`, `webInstall`, `archiveFormats`.
- Mod sources (11 files in `services/modSources`): CurseForge, Modrinth, Thunderstore, Steam Workshop, etc.; one trait `ModSource`, one impl each, wiremock tests.
- File manager routes (list/read/write/upload/download/delete) on `SafePath` ([[ADR-008 Security posture]]).
- Multipart upload streaming (multer replacement), resumable where Node did.
- Config-file editors, import/export bundle (`serverBundle`).

## Exit criteria
- Install/update/create route tests pass on Rust.
- Fuzz: archive extraction (zip-slip, symlink, bombs), path traversal corpus — zero escapes.
- Install of the 5-game sample on a clean Windows and clean Linux VM.

## Risks
Mod-source API drift, large-file performance, SteamCMD output parsing. [[Risk Register]] R-07.
