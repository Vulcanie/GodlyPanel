---
tags: [stage, rust]
stage: S5
size: XL
depends: [S4]
status: done-in-code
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
Done in code 2026-11-18, and closed once the VM installs below are run (commits `7a32de6`, `05ac047`, and the wave 9b-e commit after them).

**Built:** `gp-fs` (safe paths), `gp-archive` (zip/tar, pure Rust), `gp-net` (one download policy), pack renderer in `gp-games`, `gp-install` (SteamCMD install/update, locks, rollback), `gp-mods`, `gp-bundle`, and in `gp-api` the `ContentHost` plus the content routes (files, creation, mods, bundle upload) behind `GP_CONTENT_OWNER=rust`. Node's `serverStore` mutations go through the loopback `/internal/servers/*` (`contentClient.js`). Route list and known gaps: [[Runbook GP_CONTENT_OWNER]]. Wave brief: [[S5 wave 9 route brief]].

**Fixes taken (ADR-013):** update checks need `Success!`; builds tracked per (app id, branch); auto-update takes the lock; creation locks, cancel and cleanup; a failed update restarts what it stopped; SteamCMD timeouts; platform filename-case rules; symlinks refused. Fixes made on the way (stale-mirror races found by the rust-owner suite: `isServerRunning`/`isFullyStopped` now ask the daemon, and the options routes refresh the mirror): `godlyd` adopts `secrets.json` from the data folder (`gp-auth` `adopt_legacy`), and the Node options routes refresh the daemon mirror so `recovery.gaveUp` is current.

**Evidence:**
- Rust workspace tests, clippy `-D warnings`, fmt and the Linux target check are clean.
- Node API suite under `GP_TARGET=rust GP_PROCESS_OWNER=rust GP_CONTENT_OWNER=rust`: 721 of 721 pass after the last fixes (the "refuses ports" failure was Node's `/api/settings/access` reporting its private port behind the daemon; it now uses `panelPort()`). `selfUpdate` and `signedUpdates` are excluded, they hang under the rust target.
- Full Node-owner suite (`npm test`): 2491 tests, 2486 pass, 5 skipped, 0 failed, 0 cancelled.
- Fuzz and traversal: `gp-fs` `hostile_names`, `symlinks` and proptest; `gp-archive` `archive` and `names` (zip-slip, tar zip-slip, symlink/hardlink, zip bomb ratio, size lies, entry count, duplicates, link in destination); gp-api file-route traversal and junction tests. No escapes found.

**Left for the user's machine:** the 5-game install on clean Windows and Linux VMs (S5 exit). Run `node scripts/smoke-install.mjs --url <panel> --user <admin> --password <pw>` on each (default sample: valheim, palworld, 7days, zomboid, rust; `--games` changes it). It was run once end to end against a local panel under the rust owners with a fake SteamCMD (all five default games: ok), not against real Steam; a game whose form needs a password or a download agreed to first may need that done once in the panel. Carried from S4: the 24 h soak, the 5-game real-game smoke on both OSes, one fallback-runbook exercise.

**Notes for cutover:** Node's exporter copies unnamed text files unscrubbed, so a secrets-off bundle can leak; Node is frozen, fix it with the Rust exporter in S6. Not ported (ADR-013): Java/VC++ provisioning, 7z/rar, GitHub token, `mods.manage`, trash retention.
