---
tags: [tasks]
---
# Task Board

Legend: ☐ todo · ◐ in progress · ☑ done. Update as stages move. Stage detail lives in each stage note; plan in [[Roadmap]].

## Now
- ☑ Vault skeleton, roadmap, ADRs, stage notes, risk register
- ☑ Inventory pass: services, routes/util/config, electron/scripts/packaging, tests/harness → [[Inventory Index]]
- ☑ Wave 2 research: game Linux matrix (provisional, needs S10 verification) → [[Linux Game Matrix]]
- ☑ Decide [[Open Decisions]] D-01..D-07 (all accepted 2026-11-09)
- ☑ Commit the vault under `docs/` (D-07) — `5d33946` on `docs/rust-migration-vault`, not pushed

## S0 Foundations
- ☑ `GP_TEST_BINARY` in test harness (`1314867`) · ☑ route contract, generated + tested (`8feb134`) · ☑ data-folder contract (`6ec97b8`) · ☑ SSE events contract (`55ccfc7`) · ☑ test classification (`docs/contract/test-classification.md`) · ☑ golden fixtures (53 requests, `tests/fixtures/golden`, `node scripts/record-golden.mjs`; recorded on Windows, Linux CI run unverified) · ☑ in-process API tests converted to HTTP (23 of 39; the other 16 need Node-module seams, see test-classification.md) · ☑ `rust/` workspace + CI (gp-core, godlyd; `.github/workflows/rust.yml`; local builds use the GNU toolchain via `rustup override`)

## S1 Game packs
- ☑ Schema draft: [[Game Pack Schema Draft]] (abiotic worked example) · ☑ Game-def survey (Haiku; [[game-defs-survey-a]], [[game-defs-survey-b]]) · ☐ schema v1 · ☐ converter · ☐ Node loader + argv launcher · ☐ parity suite · ☐ UI metadata decision

## S2 Platform + Linux on Node
- ☐ platform module · ☐ replace ~20 service call sites · ☐ SteamCMD Linux · ☐ systemd + packaging · ☐ Linux CI

## S7 Integrations
- ☑ done in code: ADR-015, `gp-integrations`, daemon wiring, `GP_INTEGRATIONS_OWNER`; Rust owner 721/721, Node owner 718/718 · ☐ real test-guild slash-command sign-off (user) → [[S7 Integrations]]

## S8 Desktop shell and packaging
- ☑ done in code: ADR-016, `gp-shell-core`, `gp-update`, Tauri shell, `godlystack`, packaging scripts and CI; real Windows run of shell, update and rollback; Node owner 717/718, Rust owner 720/721 (load-only flakes pass alone) · ☐ installers, signing and clean-machine smoke (CI + mass checklist) → [[S8 Desktop shell and packaging]]

## S3–S10
## S9 Cutover and hardening
- ☑ done in code: all areas ported, proxy + `src/server` + Electron + Node-only tests deleted, `godlyctl migrate`, security pass, perf baseline (startup 342 ms vs 1993 ms, idle RSS 19 MB vs 62 MB), docs and 1.0 changelog · ☐ 2-week beta, real-machine/VM sign-offs, Linux CI of the API suite (mass checklist) → [[S9 Cutover and hardening]]

See stage notes: [[S3 Rust daemon skeleton]] · [[S4 Process engine]] · [[S5 Install and content]] · [[S6 Backups scheduler and ops]] · [[S7 Integrations]] · [[S8 Desktop shell and packaging]] · [[S9 Cutover and hardening]] · [[S10 Linux maturity]]
