---
tags: [runbook]
status: draft
---
# Runbook: desktop shell, headless stack, packages (S8)

Design: [[ADR-016 Shell and packaging]]. Stage: [[S8 Desktop shell and packaging]]. Electron stays the released app until S9; everything here is opt-in.

## Programs
| Program | What | Where |
|---|---|---|
| `GodlyPanel` (Tauri) | window, tray, login item, single instance, dialogs | `rust/shell` |
| `godlystack` | same supervisor, no window (systemd, Docker, SSH hosts) | `gp-shell-core` |
| `gp-apply-update` | swaps an unpacked update into place and rolls back on failure | `gp-update` |
| `godlyd` | the Rust daemon (S3 to S7 owners) | `godlyd` |

## Environment
| Variable | Meaning | Default |
|---|---|---|
| `GHP_STACK` | `node` (Node serves the public port) or `rust` (godlyd public, Node upstream) | `node` |
| `GHP_NODE` | path to the bundled Node binary | `<resources>/node/node(.exe)` |
| `GHP_DATA_DIR` / `--data-dir` | data folder | see ADR-016 item 7 |
| `GHP_SECRETS_DIR` | secrets folder | beside the data folder (Windows), `/etc/godlypanel` (service) |
| `GHP_PORT` | public port | `8765` |
| `GHP_SHELL_IPC` | `stdio` makes Node talk to its parent in `@@gp ` JSON lines | set by the shell |

## Run it
- Windows, from the staged folder: `GodlyPanel.exe` (add `--hidden` to start in the tray).
- Linux headless: `godlystack --service --stack node --data-dir /var/lib/godlypanel`.
- Linux package: `sudo apt install ./GodlyPanel_*.deb`, or `packaging/linux/install-stack.sh` from the tarball (`--user` for a user service).
- Docker: `docker build -t godlypanel .` then `docker run -p 8765:8765 -v gp:/data godlypanel`.

## Build it
1. `npm run setup && npm run build:ui`
2. `cd rust && cargo build --release -p godlyd -p gp-shell-core -p gp-update`
3. `node scripts/stage-app.mjs` (payload in `dist/stage`)
4. Windows: `cd rust/shell && cargo tauri build --bundles nsis`. Linux: `node scripts/build-stack-tarball.mjs`, then `cargo tauri build --bundles deb,rpm,appimage`.
CI does all of this in `.github/workflows/shell.yml` (manual run or a `v*-shell*` tag).

## Crash policy
Backoff 1, 2, 4, 8, 16, 30 s. Five crashes inside 60 s: state `crashed`, no more restarts until the user presses Restart API. 60 s of uptime resets the count. Stop = graceful request, kill after 8 s. Logs: `<data>/logs/api.log`, 10 MB, 3 generations.

## Update flow
Node downloads, verifies the signature and unpacks. It sends `apply-update` to the shell. The shell re-validates the request, copies `gp-apply-update` to a temp folder and exits. The helper waits for the parent, closes only this install's exe (by full path), swaps by rename, starts the new build, waits for the health file and restores the old build if it never appears. Data and secrets are never touched.

## Local build notes
- GNU toolchain (local only; CI uses MSVC): the shell exe needs `WebView2Loader.dll` next to it, and the linker prints a harmless ".rsrc merge failure" warning.
- Tauri's `resource_dir` is a verbatim `\?\` path on Windows; the shell strips it because Node cannot use it.
- Node empties `<data>/updates` on boot, so an update test must stage its files after the API is up.

## Checklist for the mass pass (user machines)
- [ ] Windows 11 clean machine: install the NSIS setup, first start, tray, close-to-tray, quit with a job running (warning), login item on and off.
- [ ] Ubuntu 24.04 clean VM: install the `.deb`, launch from the menu, tray, panel opens, uninstall keeps data.
- [ ] Ubuntu 22.04 and Debian 12: `.deb` (CI smoke covers headless).
- [ ] Headless: `godlypanel-stack.service` starts on boot, `systemctl stop` is graceful, a killed Node restarts.
- [ ] Docker: container healthy, data volume survives a restart.
- [ ] Update from the last Electron release to the Tauri build and back with data intact (full zip both ways).
- [ ] Deep link `godlypanel://` opens the app.
- [ ] Signing: SignPath flow on the Windows setup and portable exe.
