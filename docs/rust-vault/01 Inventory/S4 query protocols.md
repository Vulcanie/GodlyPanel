---
tags: [inventory, s4]
---

# S4 query protocols

Facts from the repo as of this note. Sources: `games/*.toml` (87 packs), `src/server/data/gameTemplates.js` (17 ids with no pack), `src/server/services/*.js`, `node_modules/gamedig` 5.3.3 (`lib/games.js`, `protocols/`).

## Summary

- Packs in `games/`: 87. Poll method: `process` for 86 (process check only, player count always 0), `gamedig` for 1 (`icarus`, `queryProtocol = "icarus"`). No pack in `games/` polls by RCON or telnet.
- `gameTemplates.js` still defines 17 ids that have no pack file: 4 RCON (`ark-asa`, `ark-ase`, `rust`, `zomboid`), 6 gamedig (`conan`, `valheim`, `enshrouded`, `7days`, `palworld`, `minecraft-modpack`), 7 process. `UNCONVERTED.md` says only terraria is still JS, so these 17 conflict with it. Unclear whether they are live (`serverCreationService.js` still imports `GAME_TEMPLATES`) or retired.
- Gamedig is used for 7 servers in total (1 pack, 6 template ids). Gamedig types in use: `icarus`, `conanexiles`, `valheim`, `enshrouded`, `sdtd`, `palworld`, `minecraft`. Five are Valve A2S (UDP), one is the Palworld REST API (HTTP), one is Minecraft (TCP status plus UDP fallbacks).
- RCON dialects: standard Source RCON (via `rcon-client`) for ARK, Rust, Zomboid and Minecraft (modpack). Two sequential variants with no reply-id matching, in `rconClient.js`: Conan Exiles and Palworld (`Palword`). No separate Minecraft wire format.
- Telnet: a plain TCP console (`telnetClient.js`), not a game protocol library. Used for 7 Days to Die kick/ban/whitelist (`playerAdmin.js`) and for a save before stop (`serverControl.js` `sendTelnetSave`): 7 Days (default `saveworld`), Empyrion (`saveandexit 0`, pack `empyrion.toml`), Soulmask (`saveworld 1`, pack `soulmask.toml`).
- Player lists: ARK-style `N. Name, id` lines (`parseRconPlayers`, last comma splits the id); Zomboid `-name` lines after `Players connected`; Rust `playerlist` JSON `DisplayName`; gamedig `players[].name` for the 7 gamedig servers, with Valheim names read from its log when the query leaves them blank. Process packs report no players at all.

## Poll dispatch (for reference)

- `pollingService.js` `POLLERS = { rcon, gamedig, process }`. Each poll is wrapped in an 8 s timeout.
- `pollRcon`: TCP pre-check on `rconPort` (1.5 s), then RCON `ListPlayers` (or the per-type command in `RCON_PLAYERS`: `players` for zomboid, `playerlist` for rust), 5 s timeout.
- `pollGamedig`: `gamedig.query({ type: server.queryProtocol || server.type, host, port: queryPort || port, socketTimeout: 4000 })`, wrapped in a 6 s timeout. Palworld also passes `username: "admin"` and `password: rconPassword`. Valheim names come from `valheimPlayers.js` when the query gives blank names.
- `pollProcess`: `checkProcess(processName)` plus `ownedProgramRunning`. Always `playerCount: 0`, `playerList: []`.
- Commands for save, stop, broadcast: `gameCommands.js` (per type) and `serverControl.js`. Free-form console input is gated by `commandScope.js` (allow or deny patterns on the first word, refuses `;`, `|`, `&&`, control characters).

## Table: packs in games/ (87)

All rows are `games/<id>.toml`. "none" in the RCON/telnet column means no RCON or telnet use in the pack or in the code paths for its `type`. Stop is the process stop in `serverControl.js` unless stated.

| pack id | poll method | gamedig type | RCON/telnet use | player-list parsing |
|---|---|---|---|---|
| abiotic | process | - | none | none (count 0) |
| acc | process | - | none | none |
| ageofchivalry | process | - | none | none |
| arma3 | process | - | none | none |
| armareforger | process | - | none | none |
| assettocorsa | process | - | none (stop closes window) | none |
| astroneer | process | - | none | none |
| atlas | process | - | none | none |
| ats | process | - | none | none |
| avorion | process | - | none | none |
| ballisticoverkill | process | - | none | none |
| bannerlord | process | - | none | none |
| barotrauma | process | - | none | none |
| battalionlegacy | process | - | none | none |
| blackmesa | process | - | none | none |
| bladesymphony | process | - | none | none |
| brainbread2 | process | - | none | none |
| chivalry | process | - | none | none |
| colonysurvival | process | - | none (pack says RCON needed for clean quit, not used) | none |
| counterstrike2 | process | - | none | none |
| craftopia | process | - | none | none |
| css | process | - | none | none |
| dayofdragons | process | - | none | none |
| dayofinfamy | process | - | none | none |
| dods | process | - | none | none |
| doubleaction | process | - | none | none |
| dst | process | - | none | none |
| dystopia | process | - | none | none |
| eco | process | - | none | none |
| empires | process | - | none | none |
| empyrion | process | - | telnet save before stop: `saveandexit 0` on `telnetPort` (`[stop]`) | none |
| ets2 | process | - | none | none |
| fof | process | - | none | none |
| garrysmod | process | - | none | none |
| hl2dm | process | - | none | none |
| hlds | process | - | none | none |
| humanitz | process | - | none | none |
| hurtworld | process | - | none | none |
| hyperchargeunboxed | process | - | none | none |
| icarus | gamedig | `icarus` (queryProtocol in `[entry.extra]`) | none | gamedig `players[].name` (Valve A2S) |
| insurgency | process | - | none | none |
| insurgencysandstorm | process | - | none | none |
| iosoccer | process | - | none | none |
| killingfloor | process | - | none | none |
| killingfloor2 | process | - | none | none |
| l4d | process | - | none | none |
| l4d2 | process | - | none | none |
| medievalengineers | process | - | none | none |
| militaryconflictvietnam | process | - | none | none |
| minecraft-vanilla | process | - | none (pack: stop closes window, then kills java; `stop` only by typing) | none |
| miscreated | process | - | none | none |
| mordhau | process | - | none | none |
| motortown | process | - | none | none |
| necesse | process | - | none | none |
| nmrih | process | - | none | none |
| ns2 | process | - | none | none |
| nucleardawn | process | - | none | none |
| ohd | process | - | none | none |
| pixark | process | - | none (rconPort reserved, RCON off) | none |
| pvkii | process | - | none | none |
| redorchestra | process | - | none | none |
| risingstorm2 | process | - | none | none |
| risingworld | process | - | none | none |
| scpsl | process | - | none | none |
| scum | process | - | none | none |
| soulmask | process | - | telnet save before stop: `saveworld 1` on `echoPort` (`[stop]`) | none |
| spaceengineers | process | - | none | none |
| squad | process | - | none | none |
| starbound | process | - | none | none |
| starrupture | process | - | none | none |
| stationeers | process | - | none | none |
| stormworks | process | - | none | none |
| survivethenights | process | - | none | none |
| svencoop | process | - | none | none |
| teamfortress2 | process | - | none | none |
| terraria-vanilla | process | - | none | none |
| tf2classified | process | - | none | none |
| theforest | process | - | none | none |
| thefront | process | - | none | none |
| theisle | process | - | none | none |
| towerunite | process | - | none | none |
| unturned | process | - | none | none |
| vein | process | - | none | none |
| warfork | process | - | none | none |
| wreckfest | process | - | none | none |
| wurmunlimited | process | - | none | none |
| zps | process | - | none | none |

Not classified: none. The pack parser (`packs.js`) accepts only `process`, `gamedig`, `rcon` in `importService.js` `KNOWN_METHODS`; all 87 fall in `process` or `gamedig`.

## Table: ids in gameTemplates.js with no pack in games/ (17)

These are the only game types that use RCON for polling or any gamedig type other than `icarus`. Unclear whether they are live (see summary).

| id (type) | poll method | gamedig type | RCON/telnet use | player-list parsing |
|---|---|---|---|---|
| ark-asa (`ark`) | rcon | - | RCON `ListPlayers`; save `saveworld`; broadcast `serverchat`; stop `DoExit` | `N. Name, id` (last comma cut) |
| ark-ase (`ark`) | rcon | - | same as ark-asa | same |
| conan (`conan`) | gamedig | `conanexiles` (valve) | RCON sequential client; stop `Shutdown`; broadcast `broadcast`; no save command | gamedig names |
| valheim (`valheim`) | gamedig | `valheim` (valve) | none | gamedig count; names from `valheim_server.log` when blank |
| enshrouded (`enshrouded`) | gamedig | `enshrouded` (valve) | none | gamedig names |
| dragonwilds (`rune`) | process | - | none | none |
| windrose (`windrose`) | process | - | none | none |
| subsistence (`subsistence`) | process | - | none | none |
| 7days (`7days`) | gamedig | `sdtd` (valve) | telnet save `saveworld` on `telnetPort` before stop; playerAdmin telnet kick/ban | gamedig A2S names (telnet options not passed, so no telnet name list) |
| palworld (`Palword`) | gamedig | `palworld` (REST) | RCON sequential client for Save, Broadcast; REST uses rconPassword as admin password | gamedig REST players |
| minecraft-modpack (`minecraft`) | gamedig | `minecraft` | RCON: `save-all flush`, `say`, `stop`, kick/ban/whitelist | gamedig `players[].name` (SLP sample, completeness unclear) |
| rust (`rust`) | rcon | - | RCON `playerlist` (JSON); save `server.save`; broadcast `say` (no reply); stop `quit` | JSON `DisplayName` |
| zomboid (`zomboid`) | rcon | - | RCON `players`; save `save`; broadcast `servermsg`; stop `quit` | `-name` lines after header |
| satisfactory (`satisfactory`) | process | - | none | none |
| vrising (`vrising`) | process | - | none | none |
| corekeeper (`corekeeper`) | process | - | none | none |
| sotf (`sotf`) | process | - | none | none |

Also: `legacy/terraria.js` (tModLoader, type `terraria`) is `process`, no RCON.

## gamedig types in use

Panel passes `type = queryProtocol || type`. Wire family from `node_modules/gamedig/lib/games.js` and `protocols/`.

| gamedig type | packs | wire family | hard to reimplement? |
|---|---|---|---|
| icarus | 1 (toml) | Valve A2S over UDP (`protocol: 'valve'`) | low to moderate |
| conanexiles | 1 (template) | Valve A2S over UDP | low to moderate |
| valheim | 1 (template) | Valve A2S over UDP (names blank, panel reads log) | low to moderate |
| enshrouded | 1 (template) | Valve A2S over UDP | low to moderate |
| sdtd | 1 (template) | Valve A2S (`sdtd.js` extends `valve.js`); its telnet branch runs only if telnet options are passed, which the panel does not do | low to moderate |
| palworld | 1 (template) | HTTP REST `/v1/api/...` with Basic auth (`palworld.js`) | low |
| minecraft | 1 (template) | Minecraft: TCP status (SLP) for vanilla, UDP GS4 query (gamespy), UDP RakNet ping (bedrock), tried in order by `minecraft.js` | moderate (three wire protocols, multi-resolver) |

Notes: gamedig has `rust` (Valve) and `satisfactory` entries, but the panel polls Rust by RCON and Satisfactory not at all. Valve A2S is one family with challenge handling (`valve.js`: an info request, a player request, and a `rules` request; byte values not checked here). GoldSrc branch in `valve.js` is not used by any pack here. Whether a Rust crate covers A2S, Palworld REST or the Minecraft three-way fallback was not checked (unclear).

## Special cases

- **Valheim** (`valheim` template): A2S gives the count but blank names (a known fault per `valheimPlayers.js`). Names come from the tail (256 KB) of `valheim_server.log`, read from "Got handshake", "Got character ZDOID from <name> : x:y", "Closing socket". Needs `-logFile`; a hand-made start script may not have it. `0:0` entries are dead characters and still connected.
- **7 Days to Die** (`7days`): status and count by gamedig `sdtd` (A2S). Console is telnet: save before stop (`saveworld` default in `sendTelnetSave`, `telnetPort` from template), and playerAdmin kick/ban/whitelist over telnet (`telnetClient.js`). Telnet output is cleaned to the text after "Executing command '<cmd>'" (`cleanTelnetOutput`), since the log is interleaved. Telnet may print a password prompt (answered when `telnetPassword` is set).
- **Empyrion** (`empyrion.toml`) and **Soulmask** (`soulmask.toml`): process status only, but a telnet save before stop (`[stop]`). Empyrion's `saveandexit 0` saves and exits in one command.
- **Minecraft vanilla** (`minecraft-vanilla.toml`): process only, no RCON, no player list. `stop` must be typed in the window by hand. Minecraft modpack (`minecraft-modpack`) is the RCON + SLP one. Live backups use `save-off` and `save-on` (`gameCommands.js`).
- **Conan Exiles** and **Palworld** (`Palword`): RCON replies carry the wrong request id (Conan, per `rconClient.js` comment). Client sends one command at a time and takes the next reply. Conan has no save command; Palworld uses `Save`.
- **Rust**: `+rcon.web 0` forces Source RCON, not WebSocket. Player list is JSON `playerlist`. `say` gets no reply, so `answersNothing` skips waiting.
- **ARK** (both): `ListPlayers` lines are `N. Name, steamid`. Name may contain commas; the id is after the last comma. Every kick or ban answers the same whether or not the id exists.
- **Zomboid**: `players` lists `-name` lines under "Players connected (n):". Stop `quit`, save `save`.
- **Process packs in general**: no player data at all. The dashboard and player tracker (`playerTracker.js`) see only online/offline for those. `pollProcess` uses `ownedProgramRunning` so another server running the same exe does not count.
- **Command scope** (`commandScope.js`): all free-form console commands go through `checkCommand` (roles: all, allow, deny; first word only; refuses chaining). The Rust side must keep this gate, not only the protocol.
- Unclear: whether gamedig's Palworld and Minecraft results include full names for every player; whether `gamedig` sdtd A2S returns names on a live 7DTD server (not run).

## Reviewer note: two game layers
Verified: `games/` has 87 packs, 86 of them process-only. The 17 games that actually use RCON or gamedig (ARK ASA/ASE, Rust, Zomboid, Conan, Valheim, Enshrouded, 7 Days, Palworld, Minecraft modpack, and 7 process ones) are **template-level definitions in `src/server/data/gameTemplates.js`**, not packs, and `UNCONVERTED.md` does not mention them. So S4 needs a decision on where polling and console config live: either move those fields into the 17 games' packs (a small S1 follow-up, makes `gp-games` the single source) or have `gp-process` read `gameTemplates.js`-equivalent data. Recommended: extend the pack schema with `[poll]` and `[console]` tables and convert the 17 in wave 1, so Rust never reads JS data.

Protocol work this implies (wave 3): Source RCON, the Conan/Palworld sequential RCON variant, Minecraft RCON, telnet, Source A2S (5 games), Minecraft SLP, Palworld REST. Unverified: Palworld and Minecraft player names, 7 Days A2S names on a live server.
