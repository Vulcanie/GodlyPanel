---
tags: [adr]
status: accepted
---
# ADR-002 Headless daemon + thin desktop shell

**Decision:** The product is `godlyd`, a headless daemon with the HTTP API. The desktop app is a thin shell (Tauri 2, [[Open Decisions]] D-02) that starts `godlyd`, shows the UI, and provides tray and window behaviour.

**Why:** Linux game hosts are mostly headless; a daemon + browser is the natural Linux story and also gives Windows users remote access they already use (`REMOTE_ACCESS.md`). Today the API is a forked child of Electron (`apiSupervisor.cjs`), so the split already exists in spirit.

**Consequences**
- The daemon needs its own supervision on Linux (systemd unit) and its own crash-restart logic on Windows (currently `apiSupervisor` backoff: 1s…30s, max 5 crashes/60s; keep that behaviour in the shell).
- Window-title / hidden-window features (`serverWindows`, `window-control.ps1`, `launch-hidden.ps1`) are Windows-only; on Linux games run without a console window and logs come from piped stdout/stderr.
- The shell is small enough to be replaced; nothing in the daemon may depend on it.
