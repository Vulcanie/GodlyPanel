---
tags: [adr]
status: accepted
---
# ADR-006 Linux game execution tiers

Every game pack declares one Linux tier:

| Tier | Meaning | Mechanism |
|---|---|---|
| **native** | The developer ships a Linux dedicated server | SteamCMD with the Linux depot; direct argv launch |
| **wine** | Windows-only server, known to run under Wine/Proton | SteamCMD with `+@sSteamCmdForcePlatformType windows`; launch via `wine`/`umu-run` in a per-server prefix; Xvfb if the game needs a display |
| **unsupported** | Doesn't work, or unverified | UI shows it as Windows-only on Linux hosts |

Rules
- Tier is stored in the pack and **verified per game** in [[S10 Linux maturity]]; until verified a game is `unsupported` on Linux, never guessed.
- Wine is opt-in per server and clearly labelled (performance and stability differ). The panel never installs system packages silently; it detects and tells the user what to install (`wine`, `xvfb`, 32-bit libs for SteamCMD).
- Per-server isolation: each game server runs as the panel's user in its own working dir; optional dedicated unprivileged user and cgroup limits in S10.
- The research vault `docs/research/games/` already holds per-game facts; the Haiku pass for the Linux matrix reads it first, web second ([[Linux Strategy]]).
