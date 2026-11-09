---
tags: [adr]
status: accepted
---
# ADR-004 One platform interface, two implementations

**Decision:** All OS-specific behaviour sits behind traits in `gp-platform` (Rust) and, for S2, a matching `src/server/platform/` module in Node. Nothing outside it checks the OS. Both implementations are written against the same interface so the Node version is the working spec for the Rust one.

| Capability | Windows today | Linux plan |
|---|---|---|
| Spawn server detached, no window | `launch-hidden.ps1`, `windowlessLauncher.js` | `setsid` + piped stdio; or systemd transient unit |
| Graceful stop | close window message (`window-control.ps1`), RCON | SIGTERM, then grace period, then SIGKILL; process group |
| Force kill tree | `taskkill /T /F` | kill process group / cgroup |
| Find server process | by exe name + ports (`serverProcesses`, `processCheck`) | pidfd tracking + `/proc` scan; ports via `/proc/net/tcp*` |
| Port → PID | netstat/PowerShell | `/proc/net/*` + `/proc/<pid>/fd` (or `ss`) |
| CPU / RAM sample | `process-resource-sample.ps1` | `/proc/<pid>/stat`, cgroup counters (sysinfo crate) |
| Firewall rules | `firewall-rules.ps1`, `firewallCheck` | detect ufw / firewalld / nftables; **advise, don't change** by default |
| Data dir lock-down | `icacls` (`lockDownDataDir.js`) | file modes 0700/0600 |
| Window titles / focus / tray | Windows only | n/a (headless) |
| Apply self-update | `apply-update.ps1` | replace binary + `exec`, or package-manager route |
| Autostart | Electron login item | systemd unit |
| Paths | `%APPDATA%`, backslashes | XDG dirs, `/`; **internal paths stored with `/` in all data files** |

**Rule:** `unsafe` is forbidden everywhere except `gp-platform` (`#![forbid(unsafe_code)]` in other crates), and every `unsafe` block there gets a comment saying what invariant it relies on.

**Windows process control in Rust** uses Job Objects (kill-tree, kill-on-close) — a real improvement over `taskkill`.
