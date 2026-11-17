---
tags: [stage, linux]
stage: S2
size: L
depends: [S1]
status: done-pending-linux-ci
---
# S2 Platform layer and Linux on Node

**Goal:** Ship a working Linux build of the existing Node app by introducing the platform interface of [[ADR-004 Platform abstraction]]. Users get Linux early, and the interface becomes the spec for `gp-platform`.

## Scope
- `src/server/platform/{index,win32,linux}.js` implementing: spawn-detached, graceful stop, kill-tree, port→PID, process sample, firewall status/advice, data-dir permissions, autostart, paths.
- Replace direct uses in ~20 services (serverControl, serverProcesses, processCheck, serverWindows, windowlessLauncher, firewallCheck, lockDownDataDir, serverResourceStats, steamcmd paths, selfUpdate, javaService, vcRedist, etc.; exact list from [[Inventory Index]]).
- Paths: normalise internal paths to `/`, convert at the OS edge ([[ADR-007 Data compatibility]]).
- SteamCMD on Linux: download/extract tarball, run with `+force_install_dir`, 32-bit lib detection.
- Linux runtime: `godlypanel` run as a service (systemd unit file + install script), headless (no Electron); `.deb` and tarball packaging; docs for ufw/firewalld.
- Disable Windows-only features cleanly in UI (feature flags from `GET /api/platform`).
- Test: Linux CI job runs API suite with the fake game; Windows suite unchanged.

## Deliverables
Linux tarball + systemd unit; `docs/linux-install.md`; platform module with tests; CI on Ubuntu 22.04/24.04 and Debian 12.

## Exit criteria
- API suite green on Linux CI.
- A native-Linux game (e.g. Minecraft Java, Valheim, Palworld) installs, starts, stops, backs up, restores on a clean VM.
- No `process.platform` check outside `platform/`.

## Risks
Windows-only assumptions hidden in utils; Java-based mod installers; permissions. [[Risk Register]] R-05.

## Inventory findings
See [[electron-scripts-packaging]]: each `resources/scripts/*.ps1` has a one-line Linux equivalent listed there, and `tests/helpers/winshim` already stubs them for CI.

## Outcome (2026-11-16)
- `src/server/platform/{index,win32,linux}.js` in place; all services use `platform.*`; a unit test forbids `process.platform` outside `platform/`. `GHP_PLATFORM=win32` forces the Windows code path (the existing Linux CI shim lane uses it).
- Linux: `/proc` process scan and sampling, detached spawn with process-group SIGTERM/SIGKILL, ufw/firewalld/nftables advice, XDG data dir, SteamCMD tarball + 32-bit lib check, `.sh` start scripts, `[launch.linux]` pack support (`supportsOs`; only Minecraft vanilla so far, Windows-only packs are hidden from the Linux Create list).
- UI: `/api/platform` + `usePlatform` hide window control, firewall button and self-update on Linux.
- Packaging: `packaging/linux/{godlypanel.service,install.sh}`, `scripts/build-linux-tarball.mjs`, `docs/linux-install.md`, `.github/workflows/linux.yml` (Ubuntu 22.04/24.04, Debian 12).
- **Open:** native-Linux exit criteria (clean-VM install/start/stop/backup/restore, Linux CI green) cannot be run on the Windows dev host; verify on first CI run. `.deb` not built (tarball only). More packs need `[launch.linux]` (srcds_run, Terraria) - tracked for S10.
