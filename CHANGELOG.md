# Changelog

## 1.0.0 (not released yet; in beta)

The panel now runs on a native program instead of Node.js and Electron, and runs on Linux. Upgrade notes: [docs/UPGRADING_TO_1_0.md](docs/UPGRADING_TO_1_0.md).

### New
- **Linux support:** Ubuntu 22.04/24.04 and Debian 12 (x86_64), as `.deb`, `.rpm`, a tarball with a systemd unit, and a Docker image.
- **One native program (`godlyd`)** serves the interface and the API, runs the servers, backups, schedules, Discord and other integrations, and applies verified updates. No Node.js, no Electron.
- **Native desktop shell** (Tauri 2, WebView2 on Windows): window, tray, close-to-tray, single instance.
- **Games as data:** every supported game is a `games/<id>.toml` file (schema v1). 104 packs ship, including the 17 that were code before.
- **`godlyctl migrate`:** the one-time data migration (adds `schemaVersion`, normalises paths), with a dry run and an automatic copy first.

### Changed
- Self-update is verified (Ed25519 signature) and swapped in by the app on both systems.
- Release builds are made from vendored dependencies; `cargo deny` and an advisory check run on every change and weekly.

### Hardening
- Hostile-server tests for every status and console protocol (A2S, Minecraft status, RCON in both dialects, Palworld REST).
- The backtracking regular-expression matcher used by game packs now stops at a work and depth limit, so a bad pattern on a long log line ends as "no match" instead of hanging or overflowing the stack.
- No `unsafe` code in any crate (the workspace forbids it).

### Removed
- The Node.js server (`src/server`), the Electron main process, and the proxy that let the two share a port.

### Known limits
See "Known limits in 1.0" in the upgrade notes.
