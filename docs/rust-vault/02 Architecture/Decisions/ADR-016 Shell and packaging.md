---
tags: [adr]
status: accepted
---
# ADR-016 Desktop shell, headless stack and packaging (S8)

Follows [[ADR-002 Daemon plus shell]] and D-02 (Tauri 2). Stage: [[S8 Desktop shell and packaging]].

## Decision
1. **One supervisor, two front ends.** `gp-shell-core` holds everything a shell needs (data/secrets/resource paths, the supervisor with `apiSupervisor.cjs`'s policy, the single-instance lock, log rotation, URL rules, the shell channel). Two programs use it: the Tauri 2 shell `GodlyPanel` (window, tray, dialogs, login item) and the headless `godlystack` (no window; what systemd and Docker run). Nothing in the daemon depends on either.
2. **The stack.** Until S9 Node still exists, so the supervisor runs a *stack*: `GHP_STACK=node` (default, same as Electron today: Node serves the public port) or `rust` (godlyd on the public port, Node as upstream on `GP_UPSTREAM`, the four owner flags on). S9 flips the default and drops Node. Same crash policy for each child: backoff 1, 2, 4, 8, 16, 30 s; 5 crashes inside 60 s means `crashed`; 60 s of uptime resets the count; stop is a graceful request, then a kill after 8 s; logs to `<data>/logs/api.log` (and `godlyd.log`), 10 MB, 3 generations.
3. **Node ships as a sidecar.** Tauri has no embedded Node (Electron's `ELECTRON_RUN_AS_NODE` is gone), so the package carries `node` (or `node.exe`) beside the app and `GHP_NODE` names it. S9 removes it.
4. **Shell channel without fork IPC.** Node used `process.send`/`process.on("message")` to talk to Electron. A plain child has no IPC pipe, so the channel is JSON lines: shell to Node on stdin, Node to shell on stdout as lines starting `@@gp ` (all other stdout stays log text). `GHP_SHELL_IPC=stdio` turns it on; under Electron (`process.send` exists) nothing changes. Messages are the existing ones, unchanged: `ready`, `bind-error`, `startup-settings`, `notify`, `apply-update`, `update-refused`, `query-active-jobs`, `active-jobs`, `shutdown`.
5. **Self-update.** Node still downloads, verifies and unpacks (until S9). The shell validates the `apply-update` request (same rules as `updater.cjs`) and starts `gp-apply-update` from a temp copy; the helper does what `apply-update.ps1` does (wait for the parent, close only the app's own exe by full path, swap the top level by rename, start the new version, wait for the health file, roll back if it never comes). `plan.json` keeps the same fields so an old Electron build can hand a plan to the new helper's format and the reverse. `gp-update` also owns the Ed25519 manifest check (keys: `GHP_UPDATE_PUBLIC_KEY` or the built-in one) and per-file SHA-256, ready for S9 when the daemon downloads itself.
6. **Update across shells (both ways).** The Tauri build is named `GodlyPanel.exe` and its "full" zip has `GodlyPanel.exe` at the top, so the Electron updater's checks (`resources/app.asar` for app mode, `GodlyPanel.exe` for full mode) accept it for a full update, and the Tauri helper accepts an Electron full zip. App-only updates are for the same shell kind. Data and secrets folders are never touched.
7. **Paths.** Windows as today (portable `data` beside the exe if it exists and is writable, else `%APPDATA%\GodlyPanel`; secrets in `.godlypanel-secrets` beside the data folder). Linux: `--data-dir`/`GHP_DATA_DIR`, else `$XDG_DATA_HOME/godlypanel` (user shell) or `/var/lib/godlypanel` (service, set by the unit), secrets in `$XDG_CONFIG_HOME/godlypanel` or `/etc/godlypanel` for the service.
8. **Packaging.** Windows: Tauri's NSIS installer plus the portable zip (kept: the updater uses it). Linux: Tauri bundler for `.deb`, `.rpm`, AppImage; a tarball with `install.sh` and a systemd unit for headless hosts; a Docker image for headless. Linux builds happen in CI (webkit2gtk is not available here).

## Why
- The supervisor and updater are where the bugs and the risk are; they are plain Rust and can be tested on any machine, so they go in libraries first and the Tauri layer stays thin.
- `godlystack` gives Linux hosts the same restart policy as the desktop without a window system.
- Keeping the channel messages and the plan fields unchanged means the Node code and tests barely change and the Electron build keeps working until S8 exits.

## Consequences
- Node gains one small module (`shellChannel.js`) in front of `process.send`.
- Two more crates in the workspace; the Tauri crate lives in `rust/shell` outside the default workspace members so `cargo test --workspace` stays quick and does not need WebView headers.
- What cannot be verified on this Windows machine: the Linux shell build and packages, the clean-machine smoke test on Ubuntu 24.04, signing. They are written, wired into CI, and listed for the mass checklist.
