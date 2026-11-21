---
tags: [checklist, testing, rust]
updated: 2026-11-21
---
# Mass checklist: testing and what is still to build

Everything that could not be proven on the dev machine, in the order to do it, plus the implementation backlog. Plan: [[Roadmap]] · status: [[Task Board]]. Nothing here is pushed; all work is on the local branch `s0-foundations`.

Legend: ☐ todo. **[CI]** a GitHub Actions job covers it once the branch is pushed. **[VM]** needs a clean machine. **[you]** only you can do it (accounts, real servers).

## 0. Before anything: get a build you can trust
- ☐ Review the branch (`git log --oneline` from `main`): S0–S9 commits, the last ones being S9 `3456f14`, `2de4bbf` (the deletion), `cf48e18`, `563cdff`, `bdcfc57`.
- ☐ Push the branch **[you]** and watch all five workflows go green: `rust.yml`, `test.yml`, `audit.yml`, `shell.yml`, `release.yml` (release only on a tag). Expect first-run fixes; Linux CI has never run for this branch.
- ☐ **[CI]** `cargo audit` and `cargo deny` (`audit.yml`): triage findings; none were run locally.
- ☐ **[CI]** `test.yml` on Linux: unit, API suite against `godlyd`, UI guides check. Known risk: `tests/helpers/winEmulation.js` (winshim) with `godlyd` on Linux is unverified. If it fails, the fix is in the test helper or the platform layer, not a reason to skip.
- ☐ Local re-run if wanted: `cd rust; cargo test --workspace -j 2 -- --test-threads=2`, then `export GP_GODLYD=<debug godlyd>; node --test --test-concurrency=2 tests/unit/**/*.test.js tests/api/*.test.js` (885/885 on 2026-11-21, about 40 min).

## 1. Packaging and clean-machine installs (S8 exit)
- ☐ **[CI]** `shell.yml`: Windows NSIS setup + portable zip build, Linux `.deb`/`.rpm`/AppImage + headless tarball, Docker image build, the Ubuntu 22.04/24.04 and Debian 12 container smokes, the Windows 11 silent-install smoke.
- ☐ **[VM]** Windows 11 clean machine: install the setup, first start, create admin, tray, close-to-tray, quit with a job running shows the warning, login item on/off, uninstall keeps data.
- ☐ **[VM]** Ubuntu 24.04 desktop: install the `.deb`, launch from the menu, tray, panel opens, uninstall keeps data. Repeat on Ubuntu 22.04 and Debian 12.
- ☐ **[VM]** Headless Linux: `install-stack.sh`, `godlypanel.service` starts on boot, `systemctl stop` is graceful (servers keep running), killing `godlyd` restarts it, `--user` install, `journalctl` shows logs.
- ☐ **[VM]** Docker: container healthy, data volume survives a restart.
- ☐ `godlypanel://` deep link opens the app (Windows).
- ☐ Fedora-family `.rpm` install (best-effort tier).

## 2. Updates and migration (highest data risk)
- ☐ **[VM]** Real self-update: a signed release → next release on Windows and on Linux; data intact; start-time health check marks it healthy.
- ☐ Forced failure: bad zip / bad signature is refused; a build that does not start rolls back and the old one restarts (S8 saw this on a debug build only).
- ☐ **[you]** Update from the **last Electron release** to the new build with a real, long-lived data folder: `godlyctl migrate --dry-run`, then the real run, check the backup it took, open the panel, check servers, accounts, schedules, backups, settings. The "and back" half is no longer possible (no Electron build); the downgrade is the backup restore in `docs/UPGRADING_TO_1_0.md`. Decide whether that is acceptable before the beta.
- ☐ Restore a Node-made backup from a real install (fixtures are synthetic).
- ☐ Real release workflow dry run: tag `v1.0.0-beta.1`, check the prerelease flag, the update manifest and `.sig`, that an installed 1.0 app does **not** auto-move to a prerelease.
- ☐ Signing: SignPath (or a certificate) for the Windows setup and exe; `release.yml` has no signing step for them yet (see section 8).

## 3. Games (S4 / S5 / S10 exit)
- ☐ **[VM]** S5 five-game install on a clean Windows and a clean Linux VM:
  `node scripts/smoke-install.mjs --url <panel> --user <admin> --password <pw>` (default sample valheim, palworld, 7days, zomboid, rust; `--games` to change).
- ☐ **[you]** Real-game smoke on both OSes for the 5-game sample: create, install, start, players visible, stop, backup, restore, update.
- ☐ Real game runs for the packs with the biggest rewrites: ARK (ASE, ASA: no `asaConfigSync`), Minecraft vanilla/forge/modpack, Terraria vanilla, Conan, Valheim.
- ☐ Linux exe names are unverified in converted packs: for each game record install log, start log, date, version in [[Linux Game Matrix]] (S10 exit: ≥ 90 % with a verified tier; top 20 end-to-end on a clean VM).
- ☐ Windows-only game hiding on Linux; Wine/Proton path (not built, section 7).
- ☐ UI browser tests against the new daemon: `npm run build:ui`, then run each `tests/ui/*.mjs` (need Chrome/Chromium). Never run with `godlyd` before; some use fake `.exe` games and may need Linux changes.

## 4. Long-running and load
- ☐ **[VM]** 24 h soak, Windows and Linux: `node scripts/soak-process.mjs --hours 24 --servers 20` (no leaked processes/handles, memory flat).
- ☐ 100-server load with real SSE browsers (the script run was a single 100-entry, 3-running, 30-client pass: 23 MB, 1.2 ms status): `GP_GODLYD=<release godlyd> node scripts/load-baseline.mjs`; repeat on Linux.
- ☐ Orphan check: kill `godlyd` and the shell at random moments during starts, updates and backups; no game server or SteamCMD left behind that the panel does not adopt on restart.
- ☐ A non-UTC time zone run of the scheduler; a run across a DST change.

## 5. Integrations **[you]** (Ark-Ragnarok is the Discord test guild)
Do not paste webhook URLs, tokens or passwords into chat, logs or commits.
- ☐ Slash commands on the real guild: `/status` (with and without a name; online flag, players, join address), `/start`, `/stop`, `/restart`, `/backup` (makes a manual backup), `/say hello` (reaches game chat as `[Discord] name: hello`), autocomplete, a non-admin is refused on every control command, replies ephemeral.
- ☐ Status post: one message edited in place each polling round; survives a restart of the panel; update alert path.
- ☐ Audit feed under a burst (429 handling), webhook failure notices.
- ☐ Real SMTP, both TLS and STARTTLS: test send, alert mail.
- ☐ Real S3-compatible backup target (AWS, MinIO, Backblaze): upload, list, restore, retention.
- ☐ Real tunnel (cloudflared / tailscale) and the community pages: join, view, listener, token rotation.
- ☐ Longer Discord gateway soak (reconnects, resume).
- ☐ `gp-backup` with `native-compression` (zstd, xz) on Linux.

## 6. Security follow-ups (S9 review; see [[S9 Cutover and hardening]])
- ☐ Fix: modpack upload extractor has no zip-bomb or symlink limits. Route it through `gp_archive::extract` with `Limits`.
- ☐ Decide per accepted finding (each written in the S9 note): config/MOTD/preset symlink escape, webhook client private addresses, S3 http, `GHP_UPDATE_PUBLIC_KEY` override, unsigned checksum fallback, requests with no `Sec-Fetch-Site`/`Origin`, default `bind_all`.
- ☐ Remove the unused `subtle` dependency; add `unsafe_code = "forbid"` to `rust/shell`.
- ☐ Fuzzing: archives, paths, protocols (RCON/query/Discord frames), config and pack parsers (no fuzz target exists yet).
- ☐ An external look at login, session and CSRF paths, the internal loopback listener (`/internal/*`, proxy key), and the `--allow-root` refusal on Linux service installs.
- ☐ Remote access hardening on headless Linux (reverse proxy + TLS) per `docs/REMOTE_ACCESS.md`.

## 7. Implementation still needed
Ordered by user impact. Features are frozen except fixes and new games (D-03), so these are fixes to carried behaviour unless marked new.

**Data and correctness**
- ☐ `DELETE /api/servers/:name` does not forget its players and does not remove its community pack link.
- ☐ Settings access lists only know the primary LAN address.
- ☐ Updates: `fromOutside` always false; "busy" ignores active jobs; stdin-close shutdown not acted on; update notification not wired to integrations; `markHealthy` happens at start; version is `0.0.0` unless `GHP_APP_VERSION` is set (stamp it at build); the Tauri shell always replaces the whole package; release manifest `electron` field empty.
- ☐ Players: windowless `deriveLaunch`; non-Windows firewall advice empty; tracker interval is a guess; `tracker.forget` not wired; config-history gaps.
- ☐ Status: Minecraft heap stats; `noteServerPlayers` / `noteServerCameOnline` hooks; retire `GP_RUST_STATUS_EVENTS`.
- ☐ Look/settings: no config history for presets and appearance.
- ☐ Jobs: export/import gaps; clone uses `std::fs` (not the daemon file API); modpack error texts are generic.
- ☐ Community: tunnel token written to `secrets.json` by its own atomic write; deep `/api/pack/a/b/c` answers 404; listener timeout 300 s.
- ☐ Daemon refuses file names with a trailing dot; `ops-sampler` thread can panic ("Tokio context shutdown") after a failed bind.
- ☐ `webgame` pack not listed in `/api/templates` (cause unknown).
- ☐ Port 8766 is no longer reserved in the shell stack (nothing listens there); confirm no game pack uses it.

**Games**
- ☐ terraria **tModLoader** has no pack: zip installs (SHA-256 check, consent) are not expressible in pack data, plus the absolute world path in `serverconfig.txt` and Workshop `.tmod` name reading. Documented as a 1.0 limit in `games/UNCONVERTED.md`; needs a pack feature (new).
- ☐ minecraft-modpack: upload id flow, CurseForge, overrides, start scripts; create-with-uploadId not wired.
- ☐ ARK `asaConfigSync` and the other pack gaps listed in each pack header and in `games/UNCONVERTED.md` (window titles and priority classes dropped; port range checks and derived ports not enforced; built-in backup lists now win over pack `[[backup]]` for those types).
- ☐ Linux `[launch.linux]` for srcds_run games and Terraria (S10).

**Tests and CI**
- ☐ Tests retired with Node code that have no Rust or HTTP replacement: web-install API tests, panel-update browser test, discordAddress text (Rust unit tests only), scopedAccess "event about no server", property tests of deleted modules. Decide which to rewrite against `godlyd`.
- ☐ Cheap Rust unit tests still missing: audit sink, `is_modpack_upload_id`, `rules_for` precedence.
- ☐ Linux CI of the whole API suite and the UI browser tests (section 0).
- ☐ `tests/api/selfUpdate.test.js:50` still lists `resources/scripts/apply-update.ps1` as a fixture entry (harmless).
- ☐ `tests/helpers/winEmulation.js` / winshim: keep or retire once Linux `godlyd` runs the suite natively.

**Release engineering**
- ☐ SignPath (or certificate) signing step in `release.yml`; `docs/CODE_SIGNING.md` describes the gap.
- ☐ Replace stale doc references to deleted Node code (`docs/contract/*` source references, `test-classification.md`, ADR-016, the S2 note) with a pointer to the git history.
- ☐ Task Board entries for S1, S2 are out of date (S1 `done`, S2 `done-pending-linux-ci`).
- ☐ Release notes: the 1.0 changelog and `docs/UPGRADING_TO_1_0.md` must say tModLoader and zip installs from packs are not available, and that Electron downgrade is a backup restore.

**S10 Linux maturity (new work, ongoing)**
- ☐ Wine/Proton path: prefix management, Xvfb, `umu-run`, per-game notes (ADR-006).
- ☐ Isolation: optional unprivileged user per server, cgroup v2 CPU/RAM limits, systemd transient units.
- ☐ Firewall helpers: detect ufw/firewalld/nftables, show exact commands, optional apply with confirmation.
- ☐ ARM64 decision (SteamCMD is x86 only).
- ☐ Fedora/Arch best-effort support; per-distro install guides and troubleshooting.

## 8. Beta and 1.0 (S9 exit; see [[Runbook Beta and 1.0 release]])
- ☐ First `v1.0.0-beta.N` prerelease tagged **[you]**.
- ☐ At least 14 days with no data-loss or orphan-process bug open; record the table in the runbook.
- ☐ Security findings fixed or accepted in writing (section 6).
- ☐ Tag `v1.0.0`; set S9 to `done`.

## 9. Housekeeping
- ☐ Delete stale build folders: `C:\gp-baseline-target`, `C:\gp-target-8a`, `C:\gp-target-8b`, `C:\gp-target-9*` (disk space), and old `.claude/` worktrees.
- ☐ Never committed on purpose: `.claude/`, `rust/fixwin.txt`.
- ☐ Sync the vault to the desktop Obsidian copy (`Tools/sync-games.mjs`).
