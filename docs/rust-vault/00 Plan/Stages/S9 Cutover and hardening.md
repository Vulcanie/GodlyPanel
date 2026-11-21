---
tags: [stage, rust]
stage: S9
size: M
depends: [S5, S6, S7, S8]
status: done-in-code
---
# S9 Cutover and hardening

**Goal:** Remove Node and the proxy; make Rust the only backend; do the security and performance pass.

## Scope
- Delete the proxy path and the Node server, `src/server`, Electron main; retire the old test harness target.
- Data migration (`godlyctl migrate`): schemaVersion everywhere, `/` paths, with automatic backup and dry run ([[ADR-007 Data compatibility]]).
- Security review per [[ADR-008 Security posture]]: fuzz archives/paths/protocols/config parsers, `cargo audit`, `cargo deny`, dependency vendoring, review every `unsafe` block.
- Performance baseline vs Node: idle RSS, startup time, 100-server load test, SSE fan-out.
- Docs: README, install guides, REMOTE_ACCESS, upgrade notes; changelog entry marking 1.0.
- Beta channel period with opt-in users before stable.

## Exit criteria
- All contract tests pass with no Node present.
- Beta ran ≥ 2 weeks with no data-loss or orphan-process bugs open.
- Security review findings all fixed or accepted in writing.

## Risks
Irreversible migration; mitigated by pre-migration backup and a documented downgrade path. [[Risk Register]] R-11.

## Result (done in code)
Decisions in [[ADR-017 Panel ownership and cutover]]; briefs in [[S9 wave briefs]]. `godlyd` answers every route; the Node server (`src/server`), the Electron main process, the proxy and the Node-only tests and scripts are deleted in one revertible commit.

| Piece | Where | Evidence |
|---|---|---|
| Panel areas (accounts, community, jobs, look, players, servers, settings, status, updates) | `gp-api/src/panel/*` | Whole `tests/api` suite run with no Node (see Final run below) |
| Creation suggest, 17 game packs (ARK, Minecraft, Valheim, ...) | `gp-api`, `games/*.toml`, `gp-games` | pack goldens, `packSchema` test, API tests |
| `godlyctl migrate` | `godlyctl/src/migrate.rs` | dry run, backup copy, idempotent; unit and integration tests |
| Headless stack and shell run godlyd only | `gp-shell-core`, `rust/shell` | `gp-shell-core` tests, Linux target check |
| Proxy removed | `gp-api` | no `GP_UPSTREAM`, `GP_*_OWNER`, `ProxyState` left; unknown `/api` paths are 404 |
| Security pass (ADR-008) | see below | secrets file mode, root refusal, findings written down |
| Performance baseline | release `godlyd` vs Node at S8, fresh data folder, no servers, same machine | startup 342 ms vs 1993 ms; idle working set 19.3 MB vs 62.3 MB; `GET /api/setup/status` 0.4 ms vs 0.61 ms average over 200 calls |
| Docs | README, CONTRIBUTING, `docs/UPGRADING_TO_1_0.md`, `docs/linux-install.md`, CHANGELOG 1.0.0 entry | link check |

Load baseline (`scripts/load-baseline.mjs`, release `godlyd`, 100 servers in `servers.json`, 3 running, 30 live-update clients): working set 23 MB idle and 24 MB with the clients; `GET /api/status` 1.16 ms average, 1.51 ms p95, 3.7 ms max; a status change reached all 30 clients within 2 ms of each other (the 18 s from the stop request includes the game's stop grace and the poll interval). No Node figure for this load (the Node app cannot run at HEAD); against the S8-era figures above it is the same order as the unloaded case.

## Security review (ADR-008)
Fixed: `secrets.json` mode is restricted after every settings save; `godlyd` refuses to run as root unless `--allow-root` / `GHP_ALLOW_ROOT=1`.
Accepted in writing (each needs local admin access or is by design): symlink escape in config/MOTD/preset/launch-area writes (admin-only, needs local write access); webhook client does not block private addresses (the admin sets the URL; http is allowed on purpose); S3 endpoint may be http or private by design; `GHP_UPDATE_PUBLIC_KEY` override (needs control of the process environment); checksum taken from unsigned release notes when no key is configured; requests with neither `Sec-Fetch-Site` nor `Origin` pass the same-origin check (non-browser clients); default `bind_all` with the LAN gate.
Open, for S10 or the beta: modpack upload extractor limits (zip bomb, symlinks); the unused `subtle` dependency; `unsafe_code` lint in `rust/shell` (no `unsafe` found by search). `cargo audit`, `cargo deny` and fuzzing could not run here; the CI jobs exist (`audit.yml`, `rust.yml`).

## Deviations and known gaps
- Players: windowless `deriveLaunch`, firewall advice empty off Windows, tracker interval is a guess, `tracker.forget` not wired, config-history gaps.
- Status: heap stats, two server-event hooks; `GP_RUST_STATUS_EVENTS` is retired with Node.
- Look and settings: no config history for presets/appearance; access lists use the primary LAN address only; deleting a server does not remove its community pack link or forget its players.
- Jobs: export/import gaps; clone uses `std::fs`; modpack error texts are generic.
- Updates: `fromOutside` is false, "busy" ignores active jobs, stdin-close shutdown is not acted on, notify is not wired to integrations, `markHealthy` runs at start, version is `0.0.0` unless `GHP_APP_VERSION` is set, the Tauri shell always replaces the whole package, release manifest `electron` is empty.
- Community: the tunnel token is written to `secrets.json` by its own atomic write; deep `/api/pack/a/b/c` is a 404; listener timeout 300 s.
- Packs: gaps are listed in each pack's header and in `games/UNCONVERTED.md` (ARK `asaConfigSync`, Minecraft modpack upload/CurseForge/overrides/start scripts, window titles and priority classes, built-in backup lists win over pack `[[backup]]` for those types).
- tModLoader (terraria) has no pack and **zip installs (GitHub-release zips) are not reachable from packs**: documented as a 1.0 limit.
- Creation with a template that has no pack answers 400 (it used to be forwarded to Node).
- Retired with the code they tested: web-install API tests, the panel-update browser test, property tests and unit tests of Node modules, the Node-only desktop and clean-machine tests, `applyUpdateScript` (the PowerShell updater is replaced by `gp-apply-update`), `updates-signed-stdio`.
- The daemon refuses file names with a trailing dot; the `ops-sampler` thread can panic ("Tokio context shutdown") after a failed bind (harmless, process exits).
- Test flake fixed on the way: backup listing order for equal timestamps (ties now break by id).
- SignPath signing is not in the new `release.yml` (see `docs/CODE_SIGNING.md`).

## Left for the user and the mass checklist (not verifiable here)
- The 2-week beta with opt-in users, and the exit criterion "no data-loss or orphan-process bugs open": procedure and log table in [[Runbook Beta and 1.0 release]]. The clock starts when the first `v1.0.0-beta.N` prerelease is published; nothing here can shorten it.
- Real-guild sign-off for Discord, SMTP, S3 and tunnels; a packaged self-update from a real release.
- Windows and Linux VM smoke runs of the packages (`shell.yml` jobs), the full API suite on Linux in CI, and the UI browser tests on Linux against `godlyd` (some use fake `.exe` games).
- 100-server load and SSE fan-out measurements; a 24 h soak with `scripts/soak-process.mjs`.
- `cargo audit`, `cargo deny`, fuzz targets in CI.

## Final run (no Node)
Debug `godlyd` only, `node --test --test-concurrency=2 --test-timeout=120000`, one machine:
- `cargo build -p godlyd`, `cargo test -p gp-api -p godlyd -p gp-shell-core` (all pass), `cargo clippy --workspace --exclude gp-shell --all-targets -D warnings`, `cargo fmt --all --check`: clean.
- `tests/unit`: 161/161.
- `tests/api`: 714 tests, 712 pass. The one failure (`updateSafety` "proceedWithoutBackup": a stop that never took effect, update gave up after 90 s) reproduced with two copies of the file running at once (1 run in 3), not alone. Cause not pinned down (the stop most likely reached a server that had just been restarted by the failed-backup path and was still starting). Fix: `wait_until_stopped` now sends the stop again every `stop_retry` (10 s) while a server is still up; unit test `a_stop_that_was_lost_is_sent_again`. The other miss was the harness's 120 s per-file limit (the file takes 83 s alone; `npm test` has no per-file limit).
- The earlier failures (sharedSaves "worlds in profile folder", golden port race) did not recur.

### Rerun after the stop-retry fix
`node --test --test-concurrency=2` over `tests/unit` + `tests/api` (no per-file limit), debug `godlyd`, no Node server: **885 tests, 885 pass, 0 fail, 0 cancelled.** This meets "all contract tests pass with no Node". Still open: the 2-week beta and the sign-offs listed above.
