---
tags: [stage, rust]
stage: S8
size: L
depends: [S3]
status: done-in-code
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

## Result (done in code)
Decisions in [[ADR-016 Shell and packaging]]; operations in [[Runbook Desktop shell and headless stack]]; briefs in [[S8 wave briefs]]. One supervisor (`gp-shell-core`) has two front ends: the Tauri `GodlyPanel` (`rust/shell`) and the headless `godlystack`. `GHP_STACK=node|rust`, default `node` (S9 flips it). Electron is untouched and still builds.

| Piece | Where | Evidence |
|---|---|---|
| Supervisor (backoff, crash budget, graceful stop, log rotation), shell channel, instance lock, URL rules, stack specs | `gp-shell-core` | 67 unit tests; fmt and clippy `-D warnings` clean; Linux target check |
| Signed manifest verify, update request validation, swap and rollback helper `gp-apply-update` | `gp-update` | 29 tests with fixtures |
| Shell channel on the Node side (`@@gp ` stdout lines, stdin JSON lines) | `src/server/services/shellChannel.js` | 5 unit tests |
| Tauri shell: window (WebView2), tray, close-to-tray, single instance, Restart API, quit with jobs warning, deep-link scheme, `window.godlyPanel` bridge | `rust/shell` | Real Windows runs (debug, GNU toolchain): window opens and loads the UI, child restart, second launch shows the first, close-to-tray, killing the shell kills Node |
| Self-update | `gp-apply-update` + shell | Real Windows run: full update succeeded with data intact; a forced failure rolled back, restarted the old build, data intact |
| Packaging | `scripts/stage-app.mjs`, `scripts/build-stack-tarball.mjs`, `packaging/linux/*`, `Dockerfile`, `.github/workflows/shell.yml` | Stage script run locally; installers are built in CI |
| Node regression | whole API suite | Node owner 717/718 (one load-only flake that passes alone); Rust owner 720/721 (one load timeout in `updateSafety`, 20/20 alone) |

## Deviations
- The WebView2 permission denial Electron applied is not replicated.
- Notification click-to-open is not supported; the `godlypanel://` scheme only registers (Electron had no equivalent).
- Node ships as a sidecar until S9; zip-level unpack stays in Node; daemon-side update routes move in S9.
- The Windows temp copy of the helper is left behind; the shell sweeps old `gp-update-*` temp folders on start.

## Left for CI and the mass checklist (not verifiable here)
The Linux shell build and `.deb`/`.rpm`/AppImage, the NSIS bundle (`cargo tauri build`), SignPath signing, the clean-machine smoke on Windows 11 and Ubuntu 24.04 (the `shell.yml` smoke jobs cover a headless install on Ubuntu 22.04/24.04 and Debian 12), the Electron-to-Tauri-and-back update with real release zips, a real tray click, and the quit-with-jobs dialog. The list is in the runbook. The exit criteria are met in code and only wait on those runs.
