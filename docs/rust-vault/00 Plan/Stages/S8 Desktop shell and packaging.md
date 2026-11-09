---
tags: [stage, rust]
stage: S8
size: L
depends: [S3]
status: not-started
---
# S8 Desktop shell and packaging

**Goal:** Ship `godlyd` as the thing Electron used to host, and (per D-02) replace Electron with a small Tauri 2 shell. See [[ADR-002 Daemon plus shell]].

## Scope
- Shell: start/monitor `godlyd` (backoff 1s–30s, max 5 crashes/60 s as in `apiSupervisor.cjs`), tray, window state, deep links, single-instance lock, log rotation.
- Keep the Electron build working until this stage exits; shell choice can be revisited if WebView2/WebKitGTK problems appear (R-10).
- Packaging: Windows installer (NSIS/MSI) with code signing (SignPath flow), Linux `.deb`, `.rpm`, AppImage/tarball, systemd unit, Docker image (headless).
- Self-update in Rust: signed manifest verify (`updateSignature`), download, swap + restart on both OSes; replaces `apply-update.ps1`.
- Installer scripts (`resources/scripts/*.ps1`) replaced by platform code or removed.

## Exit criteria
- Clean-machine smoke test passes on Windows 11 and Ubuntu 24.04 using the new installer.
- Update from the last Node/Electron release to the Rust build and back (until S9) works with data intact.

## Risks
Signing pipeline changes, WebView differences, update bootstrapping. [[Risk Register]] R-10.

## Inventory findings
See [[electron-scripts-packaging]]: zip-only packaging today, custom Ed25519 updater, and the `window.godlyPanel` IPC surface plus GHP_* env vars are contracts to keep. The updater must only close the app's own exe.
