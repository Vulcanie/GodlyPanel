---
tags: [linux]
---
# Linux Strategy

**Order:** Linux ships on the Node app first ([[S2 Platform layer and Linux on Node]], needs [[S1 Game packs as data]]), then carries into Rust via the same platform interface ([[ADR-004 Platform abstraction]]). Maturity work continues in [[S10 Linux maturity]].

## What blocks Linux today
1. Game definitions emit Windows `.bat` scripts → fixed by S1 (argv launch).
2. ~20 services call powershell, taskkill, netstat, icacls, `.exe` names → fixed by S2 platform module.
3. Electron-only shell, Windows installer, `apply-update.ps1` → headless daemon + systemd + packages ([[S8 Desktop shell and packaging]]).
4. SteamCMD paths/bootstrap are Windows-specific → Linux tarball + 32-bit libs.
5. Backslash paths stored in data files → normalise to `/` ([[ADR-007 Data compatibility]]).

## Target platforms
Ubuntu 22.04 / 24.04, Debian 12, x86_64 (supported). Fedora/Arch best-effort. ARM64 undecided (SteamCMD is x86-only).

## Game tiers
native / wine / unsupported per [[ADR-006 Linux game execution]]. Status per game lives in [[Linux Game Matrix]].

## Runtime model
`godlyd` as a systemd service (user or system unit), UI in any browser, optional reverse proxy. Refuses root unless `--allow-root`. No Electron on Linux.

## Not planned
Auto-installing system packages silently; Windows-only features (window titles/focus, tray on headless).
