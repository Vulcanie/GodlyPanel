---
tags: [stage, rust]
stage: S5
size: XL
depends: [S4]
status: in-progress
---
# S5 Install and content

**Goal:** Everything that gets files onto disk runs in Rust: SteamCMD installs and updates, server creation, uploads, archives, mod sources, the file manager, bundles. Ownership, the `servers.json` writer and the Rust-to-Node backup call are decided in [[ADR-013 Content ownership and servers.json]].

## What exists today (Node)
Inventory notes (wave 0): `S5 install and update pipeline`, `S5 archives uploads and file manager`, `S5 mod sources and pack rendering` in `01 Inventory`. Headlines: all archive work is Windows `tar.exe` plus adm-zip with name-only zip-slip checks; creation is an in-memory job polled over HTTP (no cancel, no lock); update trusts only the SteamCMD exit code; auto-update bypasses the server lock; three different download policies; `gp-games` has only the `Launch` recipe and runtime profiles, no pack renderer.

## Scope
- `gp-fs`: `SafePath` (port of `util/safePath.js`/`resolveInside`), per-platform name rules, atomic write with `.bak`, trash, list/read/write/rename/mkdir/delete/zip-download, editable-file rules.
- `gp-archive`: zip, tar(.gz/.zst/.xz) read with pre-write entry checks and bomb guards; zip64 write with UTF-8 names; legacy windows-1252 names; no-follow file creation; proptest and fuzz corpus.
- `gp-net`: the one guarded HTTPS client (no auto-redirect, per-hop check, pinned address, caps, checksum, backoff).
- `gp-install`: SteamCMD provisioner and driver, build tracker, creation jobs (lock, cancel, cleanup, events), update flow (with backup call to Node), auto-update, XNA prerequisite, `servers.json` store.
- `gp-games` (extension): pack loader and renderer (`planPack`, argv, `.bat`, secrets, saved `launch`), golden parity with the Node renderer.
- `gp-mods`: `ModSource` trait and the 11 sources, installer with rollback, modpacks, Thunderstore.
- `gp-bundle`: `.gpserver` export and import.
- `gp-api`: the S5 routes (streaming multipart), `/internal/servers/*`, Node `contentClient.js`, `GP_CONTENT_OWNER`.

## Waves
| Wave | Work | Done when |
|---|---|---|
| 0 research (Haiku) | Three inventory notes | Done |
| 1 `gp-fs` | SafePath, name rules, atomic write, trash, file ops; proptest traversal corpus | Unit + property tests, zero escapes |
| 2 `gp-archive` | Zip/tar read and write, guards, fuzz corpus | Corpus tests: zip-slip, symlink, bomb, odd names |
| 3 `gp-net` | Guarded client against a local stub server | Redirect, rebinding-pin, cap, checksum, backoff tests |
| 4 `gp-games` renderer | Pack loader and renderer, golden parity | Goldens generated from Node match byte for byte (argv quoting, `.bat`) |
| 5 `gp-install` core | `servers.json` store, SteamCMD driver (fake steamcmd), build tracker, prerequisites | Tests with a fake `steamcmd` binary |
| 6 `gp-install` flows | Creation jobs, update flow, auto-update, rollback | Job tests incl. cancel, lock, cleanup, update-failure restart |
| 7 `gp-mods` | Trait, 11 sources, installer, modpacks | Stub-server tests per source |
| 8 `gp-bundle` | Export/import | Round-trip and secret-scrub tests |
| 9 routes and cutover | S5 routes, internal servers API, `contentClient.js`, flag, `GP_TARGET=rust` suite, runbook | Route tests pass on Rust; handover and fallback written |

Waves 1 to 3 are independent and can run as parallel Haiku jobs on separate crates. Wave 4 can run beside them. Waves 5 and 6 need 1 to 4; 7 and 8 need 1 to 3.

## Exit criteria
- Install, update and create route tests pass against Rust.
- Fuzz: archive extraction (zip-slip, symlink, bombs) and the path-traversal corpus produce zero escapes.
- Install of the 5-game sample on a clean Windows and a clean Linux VM (needs the user's machines).
- Node content area disabled behind `GP_CONTENT_OWNER` with a fallback runbook.

## Risks
Mod-source API drift, large-file performance, SteamCMD output parsing ([[Risk Register]] R-07). New: two programs touching `servers.json` during cutover (mitigated by one writer), and the Rust-to-Node backup call until S6.

## Decisions made here, for you to veto
See [[ADR-013 Content ownership and servers.json]] (one writer for `servers.json`, one download policy, Rust archives, the fix list, what is not ported).

## Progress
Wave 0 done 2026-11-18. Plan accepted under `/goal complete S5`.
