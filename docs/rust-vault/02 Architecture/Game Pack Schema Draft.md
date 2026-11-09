---
status: draft
stage: S1
---
# Game pack schema v1 (draft)

Worked example: `src/server/data/games/abiotic.js` expressed as a pack. Purpose: check that the schema in [[ADR-003 Game packs as data]] covers a typical LOGIC def (see [[game-defs-survey-a]]). Not final; the converter and parity suite ([[S1 Game packs as data]]) will refine it.

What the JS def does, mapped to schema parts:

| JS | Pack part |
|---|---|
| `template.id/displayName/type/method/updateAppId/storeAppId/sharedInstall/installLayoutRoot` | `[game]`, `[install]` |
| `fields`, `fieldMeta`, `ports` | `[[field]]`, `[[port]]` with `min/max/default/pattern` |
| `slots()` clamp, `quoted()`, `windowTitle()` | field `clamp`, argv (no cmd escaping needed) |
| `buildStartScript` (`cd /d`, `start /MIN`, conditional args) | `[launch]` argv with `cwd` and `arg_if` |
| `buildConfigFile` (SANDBOX_DEFAULTS loop) | `[[config_file]]` kind `ini` with a `[config_file.defaults]` table |
| `buildServerEntry` (paths, processName) | derived by the loader; `process_name` only where it differs from the exe |
| `backup.paths`, `logs`, `launchOptions` | `[[backup]]`, `[[log]]`, `launch_options` |

```toml
schema = 1

[game]
id = "abiotic"
name = "Abiotic Factor"
type = "abiotic"
method = "process"

[install]
steam_app_id = "2857200"       # server app
store_app_id = "427410"
shared = false
layout_root = ""

[[field]]
key = "sessionName"
label = "Server Name (shown in the server list)"
type = "text"
default_from = "name"
[[field]]
key = "serverPassword"
type = "password"
[[field]]
key = "adminPassword"
type = "password"
[[field]]
key = "maxPlayers"
type = "int"
min = 1
max = 24
default = 6

[[port]]
key = "port"
label = "Game Port (UDP)"
default = 8950
proto = "udp"
[[port]]
key = "queryPort"
label = "Query Port (UDP)"
default = 8952
proto = "udp"

[launch]
cwd = "AbioticFactor/Binaries/Win64"
[launch.windows]
exe = "AbioticFactorServer-Win64-Shipping.exe"
[launch.linux]
exe = "AbioticFactorServer-Linux-Shipping"   # unverified; see Linux Game Matrix
args = [
  "-log", "-useperfthreads",
  "-MaxServerPlayers={maxPlayers}",
  "-PORT={port}", "-QueryPort={queryPort}",
  "-SteamServerName={sessionName}",
  "-WorldSaveName=Cascade",
  "-SandboxIniPath=Config/WindowsServer/SandboxSettings.ini",
]
args_if = [
  { when = "serverPassword", arg = "-ServerPassword={serverPassword}" },
  { when = "adminPassword",  arg = "-AdminPassword={adminPassword}" },
]

[[config_file]]
path = "AbioticFactor/Saved/Config/WindowsServer/SandboxSettings.ini"
kind = "ini"
section = "SandboxSettings"
write = "if_missing"
[config_file.defaults]
GameDifficulty = "1"
HardcoreMode = "False"
# ... remaining keys from SANDBOX_DEFAULTS, order preserved

[[backup]]
path = "AbioticFactor/Saved/SaveGames"
label = "Saved worlds and admin list"
[[backup]]
path = "AbioticFactor/Saved/Config/WindowsServer/SandboxSettings.ini"
label = "World rules (sandbox settings)"

[[log]]
kind = "dir"
path = "AbioticFactor/Saved/Logs"
label = "Game log"
```

## Findings from the exercise
- `[launch]` needs one shared `args` list with per-OS `exe`; the example shows `args` under `launch.linux` only to keep it short. Final form: top-level `args` plus optional `[launch.<os>]` overrides.
- Forward slashes everywhere; the loader converts per OS. This removes the backslash notes flagged in the survey.
- `args_if` is the one conditional primitive; nested conditions (theforest, thefront, pixark) will need `when_all`/`when_any` or a computed field.
- A computed field (`derive = "port + 2"`) is needed for port fallbacks (theforest, thefront, warfork).
- The empty-password rule ("leaving it off is what turns password admin off") is expressed by `args_if`, and the parity tests must cover empty vs set.
- Step types still to specify: `steamcmd_workshop`, `web_install`, `copy_if_missing`, `ini_set`, `random_secret` (see S1 survey results).
