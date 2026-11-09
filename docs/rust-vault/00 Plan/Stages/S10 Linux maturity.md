---
tags: [stage, linux]
stage: S10
size: L
depends: [S2]
status: not-started
---
# S10 Linux maturity (ongoing)

**Goal:** Take Linux from "works for native games" to first-class. Starts after S2 and runs alongside the Rust stages.

## Scope
- Verify every game's Linux tier ([[ADR-006 Linux game execution]]); fill the [[Linux Game Matrix]] with evidence (install log, start log, date, version).
- Wine/Proton path: prefix management, Xvfb, `umu-run`, per-game launch notes.
- Isolation: optional dedicated unprivileged user per server, cgroup v2 CPU/RAM limits, systemd transient units.
- Firewall helpers: detect ufw/firewalld/nftables, show exact commands, optional apply with confirmation.
- Distros: Ubuntu 22.04/24.04, Debian 12 supported; Fedora/Arch best-effort.
- ARM64: decide whether to support (SteamCMD is x86 only; Minecraft/Java games would work).
- Docs: per-distro install guide, troubleshooting, headless remote-access hardening.

## Exit criteria
Matrix has ≥ 90 % of games with a verified tier; top-20 games verified end-to-end on a clean VM.
