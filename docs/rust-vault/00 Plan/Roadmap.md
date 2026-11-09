---
tags: [plan]
status: proposed
---
# Roadmap

Strategy: **strangler migration** ([[ADR-001 Strangler migration]]). A Rust daemon is introduced early and takes over the API one area at a time; anything not yet ported is proxied to the old Node server. At every stage the product ships and works. The React UI is untouched until the shell stage.

Sizes: S = days, M = 1–2 weeks, L = 3–5 weeks, XL = 6+ weeks, for one person working with Claude. They are rough and will be re-estimated at the start of each stage.

| Stage | Name | Size | Depends on | Ships to users? |
|---|---|---|---|---|
| [[S0 Foundations and contract freeze]] | Inventory, API contract, parity harness | M | — | no |
| [[S1 Game packs as data]] | 89 JS game files → TOML, argv launch | L | S0 | yes (Node reads them) |
| [[S2 Platform layer and Linux on Node]] | OS abstraction + Linux alpha on the existing app | L | S1 | yes — first Linux build |
| [[S3 Rust daemon skeleton]] | axum server, data store, auth, SSE, proxy to Node | L | S0 | internal |
| [[S4 Process engine]] | start/stop/crash/stats/ports/RCON/query, Win + Linux | XL | S2, S3 | yes (flag) |
| [[S5 Install and content]] | SteamCMD, create/clone/import, mods, files | XL | S4 | yes (flag) |
| [[S6 Backups scheduler and ops]] | backups + S3, scheduler, auto-update, metrics | L | S4 | yes (flag) |
| [[S7 Integrations]] | Discord, email, cloudflared, tailscale, community | L | S3 | yes (flag) |
| [[S8 Desktop shell and packaging]] | Tauri shell, tray, signed self-update, installers | L | S3 | yes |
| [[S9 Cutover and hardening]] | remove Node, data migration, security review, beta | M | S4–S8 | yes — 1.0 candidate |
| [[S10 Linux maturity]] | Wine/Proton tier, per-game Linux verification, distro CI | L, ongoing | S2 | yes |

## Order and parallelism
```mermaid
graph LR
S0 --> S1 --> S2 --> S4
S0 --> S3 --> S4
S3 --> S7
S3 --> S8
S4 --> S5 --> S9
S4 --> S6 --> S9
S7 --> S9
S8 --> S9
S2 --> S10
```
S1/S2 (Node-side Linux) and S3 (Rust skeleton) are independent and can overlap. S5, S6, S7, S8 are independent of each other once S4 and S3 exist, so they are the natural places to use parallel sessions.

## Rules that apply to every stage
- A stage is done only when its exit criteria in the stage note pass, including the shared API tests run against the Rust binary where applicable.
- Each Rust module gets a note in `01 Inventory` updated with `ported: yes/no` (see [[Task Board]]).
- No stage rewrites the React UI. UI changes are allowed only when an API change is unavoidable, and then the contract note is updated first.
- Data directory formats stay backward compatible until [[S9 Cutover and hardening]] ([[ADR-007 Data compatibility]]).
