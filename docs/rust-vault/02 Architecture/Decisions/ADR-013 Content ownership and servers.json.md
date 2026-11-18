---
tags: [adr, rust, content]
status: accepted
stage: S5
---
# ADR-013 Content ownership and `servers.json`

## Problem
S5 moves everything that puts files on disk: server creation, SteamCMD installs and updates, the file manager, uploads, archives, mod sources, bundles. Three things cross the Node/Rust line: (1) `servers.json` is written by Node's `data/serverStore.js` and ADR-012 promised Rust would take it over here; (2) Node code that stays until S6/S7 (scheduler, Discord commands, auto-update, backups, the Discord/notifier listeners) calls `updateServer`, `serverStore` and the file helpers; (3) the update flow takes a backup first, and backups are S6.

## Decision
1. **Routes follow ADR-011.** `godlyd` answers the S5 routes itself (files and uploads, server creation, update, mods and modpacks, bundles, config-file save, server-settings writes); everything else is still proxied to Node. Uploads and downloads stream in Rust, never through the proxy.
2. **One writer for `servers.json`.** With `GP_CONTENT_OWNER=rust`, `godlyd` is the only writer (atomic temp + rename + `.bak`, same shape, same key order). Node's `serverStore.js` mutations become calls to a loopback internal API (`/internal/servers/...`, ADR-010 key); Node reads keep using the file and re-read it on size or mtime change, as `users.json` does. Default `node` until the stage exits; the fallback is the runbook, as in ADR-012.
3. **Node stays a client for what it still owns.** A new `contentClient.js` (the only code that speaks the new internal endpoints) is used by the scheduler, Discord, auto-update and anything else that creates, updates or edits a server. Callers do not change.
4. **Rust calls Node for backups.** The update flow's pre-update backup, and restore-on-failure, call Node's backup service over the existing loopback proxy path with the caller's identity (ADR-010) until S6 moves backups. Same for Discord/notifier events: Rust publishes activity through the S4 feed.
5. **One download policy.** Every outbound fetch (mod sources, Thunderstore, modpacks, web installs, SteamCMD bootstrap, XNA MSI) goes through one `gp-net` guarded client: https only, no automatic redirects (each hop re-checked), checked address pinned to the connection (closes the DNS-rebinding gap), size cap, optional checksum, bounded retry with backoff on 429/5xx. The Thunderstore "disable the check" env switch is not ported.
6. **Archives are Rust, not `tar.exe`.** `gp-archive` reads zip and tar (gz, plus zstd/xz where the Node bsdtar path accepted them) and writes zip64 with UTF-8 names. Every entry is checked before anything is written (name, symlink/link type, entry count, declared and actual size, ratio); files are created without following links. 7z/rar stay unsupported except where SteamCMD already handles them on Linux.
7. **Fixes taken during the port** (allowed by D-03, each covered by a new test): update checks SteamCMD's `Success!` and retries `Missing configuration` like creation does; build tracking is per app id *and* branch; auto-update takes the server lock and does not mark a failed rollout as seen; creation takes a per-name/port lock, can be cancelled and cleans its partial folder; a failed update restarts what it stopped; timeouts on every SteamCMD run; per-platform filename case rules (case-sensitive on Linux); symlinks refused before extraction. Behaviours that tests pin today are kept.
8. **Not ported (frozen, D-03):** Java/VC++ provisioning (none exists in Node beyond the Minecraft modpack script and the Terraria XNA MSI, both kept), 7z/rar support, a GitHub token setting, a `mods.manage` permission (routes stay admin-only), trash retention (scheduled purge goes with S6).

## Alternatives rejected
- **Dual writers to `servers.json`** with a lock file: two programs, two atomic-write implementations, subtle lost updates.
- **Node keeps all content routes, Rust only supplies libraries:** no streaming win, and the exit criterion ("route tests pass on Rust") would not be met.
- **Port backups here to avoid Rust→Node calls:** breaks one-stage-one-risk ([[ADR-001 Strangler migration]]).

## Consequences
- A second internal surface (`/internal/servers/*`) under the ADR-010 key, loopback only.
- Rust needs an HTTPS client (`reqwest` with rustls, no default features; `Policy::none()`, `resolve_to_addrs`) and archive crates (`zip`, `tar`, `flate2`, `zstd`, `xz2` or pure-Rust equivalents); each is reviewed for `unsafe`-free use at the call site (the workspace forbids our own `unsafe`).
- Parity for pack rendering (Windows argv quoting, `.bat` rules) is by golden files produced by the Node renderer.
