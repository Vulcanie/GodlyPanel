---
tags: [risk]
---
# Risk Register

| ID | Risk | Likelihood | Impact | Mitigation | Stage |
|---|---|---|---|---|---|
| R-01 | Rewrite scale (~29k lines, ~100 services) outruns capacity | H | H | Strangler migration, ship per stage, stop-anywhere design ([[ADR-001 Strangler migration]]) | all |
| R-02 | Node/Rust dual writers corrupt shared data files | M | H | One owner per file, atomic writes, ownership table per stage ([[ADR-007 Data compatibility]]) | S3+ |
| R-03 | Game-pack conversion subtly changes launch commands | M | H | Parity suite per game and input matrix; 5-game real smoke | S1 |
| R-04 | Tests coupled to Node internals, can't reuse as oracle | M | M | Classification in S0; port-or-drop list | S0 |
| R-05 | Hidden Windows assumptions in utils/services | H | M | Platform module + Linux CI early; grep gates for `process.platform`, `.exe`, `\\` | S2 |
| R-06 | Orphaned game processes at Node→Rust handover | M | H | Adopt-by-port on start, handover test, S4 moves process area atomically | S4 |
| R-07 | Mod-source APIs change / fragile scraping | M | M | wiremock + contract tests, graceful degrade | S5 |
| R-08 | Backup/scheduler timezone and format bugs | M | M | Fake clock tests, cross-restore Node↔Rust | S6 |
| R-09 | Rust Discord/gamedig libraries less complete than Node ones | M | M | Gap list in S4/S7; own implementations for small protocols | S4,S7 |
| R-10 | Tauri WebView2/WebKitGTK differences, signing pipeline change | M | M | Keep Electron until S8 exit; SignPath dry run | S8 |
| R-11 | Irreversible data migration at cutover | L | H | Auto backup, dry run, documented downgrade, beta period | S9 |
| R-12 | Feature freeze on Node causes divergence / lost momentum | M | M | Only fixes and new games (as packs) on Node; packs are shared | all |
| R-13 | `unsafe` needed on Windows creeps beyond gp-platform | L | M | `forbid(unsafe_code)` lint, review gate | S4 |
| R-14 | **Expectation gap on "memory safety"**: Node is already memory-safe; real exposure is path traversal, arg injection, auth logic | H | M | Hardening stage, fuzz + property tests, security review ([[ADR-008 Security posture]]) | S9 |
| R-15 | Wine/Proton instability makes Linux look bad | M | M | Label as experimental, per-game verification ([[ADR-006 Linux game execution]]) | S10 |
