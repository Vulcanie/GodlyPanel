---
tags: [stage]
stage: S1
size: L
depends: [S0]
status: not-started
---
# S1 Game packs as data

**Goal:** Replace 89 executable JS game definitions with declarative TOML packs and argv-based launch, still running on the Node server. See [[ADR-003 Game packs as data]].

## Scope
1. **Survey** (Haiku): for each of `src/server/data/games/*.js` list which exports exist, whether `buildStartScript`/`buildConfigFile`/`buildServerEntry` contain real logic (loops, conditionals beyond field substitution), and special helpers. Output: [[game-defs-survey-a]] and [[game-defs-survey-b]] (done 2026-11-09). Gives the D-06 (Lua) answer.
2. **Pack schema v1** (TOML + JSON-Schema file) and a loader/validator in Node (`src/server/games/packs.js`).
3. **Converter**: evaluates each JS def over a matrix of sample inputs, emits a TOML pack. Flags defs it cannot convert.
4. **Launcher change**: Node spawns the executable with argv (no `.bat` for execution). The `.bat` is still generated for manual use, from the argv.
5. **Parity tests**: for every game and input matrix, new argv == command line produced by the old script (parsed). Config-file output byte-identical.
6. **UI metadata**: decide whether `ui/src/catalog/games/*` is generated from packs or served by `GET /api/games`.
7. Remove sanitiser code made redundant by argv (keep field validation).

## Deliverables
`games/*.toml` (89), schema, converter, loader, parity suite; old JS defs deleted at end of stage.

## Exit criteria
- All existing tests pass with packs only.
- Parity suite green for all 89 games.
- Zero `.bat` files executed by the panel (grep + test).
- Real-game smoke on a sample of 5 popular games (Minecraft, Valheim, ARK, Palworld, Abiotic Factor).

## Risks
Subtle quoting differences, games whose `.bat` does multi-step things (copy files, set env, chain commands) — pack needs `[[pre_launch]]` steps. [[Risk Register]] R-03.

## Survey results (2026-11-09)
Source: [[game-defs-survey-a]] (44 games) and [[game-defs-survey-b]] (44 games); `index.js` skipped. Haiku-written, spot-checked only.

- **DATA 0 / TEMPLATE 0 / LOGIC 88.** Every def has a helper that validates, sanitises, clamps or builds lines in code, so no def converts by simple substitution.
- **Most of that logic is generic**, not game-specific: `batSafe`/`cfgText`/`iniText` sanitisers, `portOf`/`portNumber` range checks that throw, player/memory clamps, map-name checks, conditional password args, and config files assembled line by line. The pack schema should express these declaratively: typed fields with `min`/`max`/`pattern`/`required`, an `arg_if` conditional, and `[[config_file]]` templates (ini, cfg, json, xml, properties). With argv launch the cmd-escaping helpers (`batSafe`, `quoted`) disappear.
- **Game-specific logic that does not fit data (~15 games):**
  - Mod/addon download steps that run SteamCMD and move or copy files: l4d2 (VPK magic check), terraria (`.tmod` binary parser, `enabled.json`), squad (Workshop folder moves).
  - Custom web installs: minecraft-vanilla (Mojang jar resolver, EULA), terraria-vanilla (zip plus XNA MSI with pinned SHA-256).
  - Generated secrets: soulmask (random admin password).
  - In-place edits of existing config: redorchestra (`setIniValue`), squad (`setLine` on Server.cfg).
  - Name/ID rules: spaceengineers (Windows reserved-name check), stationeers (`worldOf` lookup), unturned (`parseWorkshopIds`, path-length warning), starrupture (worldName slice, DSSettings JSON).
  - Computed launch parts: theforest and thefront (port fallbacks), pixark (URL from conditional parts), wurmunlimited (xcopy seed), wreckfest (copy-if-missing).
- **Answer to D-06:** the claim "few games need logic" holds only after the declarative schema covers the common patterns above. Lua (or a native Rust hook) is then needed for about 15 of 89 games, mostly download steps. Prefer a small set of built-in step types (`steamcmd_workshop`, `web_install`, `copy_if_missing`, `ini_set`, `random_secret`) so Lua is only the last resort. The schema design (ADR-003) must include these step types.
- **Caveat:** the converter in scope item 3 cannot be fully automatic. Expect semi-manual conversion with the parity suite as the safety net.

## Status (2026-11-16)
- **Done:** schema v1 (validator + `docs/game-packs/pack-schema-v1.json`), 87 of 88 packs, parity suite green, `/templates` listing read from packs, install steps (`copy_if_missing`, `ini_set`, `line_set`, `workshop_download`).
- **Converter (item 3): superseded.** Conversion was semi-manual with the parity suite as the safety net, as the survey predicted. Nothing to build.
- **Launcher (item 4), pack games:** servers created from a pack carry `launch.fromPack`; `serverControl.launchServer` then starts the program directly. No-window mode spawns it as before; minimized/hidden modes use `resources/scripts/launch-direct.ps1` (PowerShell `Start-Process` on the exe with its argument line, folder and env, no cmd, no .bat). Games without a pack still use the `.bat` path. Tests: `tests/unit/directLaunch.test.js`.
- **Still open:**
  - The manual `.bat` is still written from the JS template. Parity guarantees its command line equals the pack's argv, so it is equivalent; generating it from the pack is only needed once the JS defs are deleted.
  - "Zero .bat executed" holds for pack-created servers only. Servers created earlier, and terraria (tModLoader), keep the `.bat`. Re-deriving old entries is a separate step.
  - Priority: no JS def sets a process priority in its `.bat`, so nothing is lost in the direct path (priority stays a windowless-mode setting). Window titles are not carried.
  - Sanitiser removal (item 7) and deleting the JS defs wait until real-game smoke passes.
  - 5-game real smoke (Minecraft, Valheim, ARK, Palworld, Abiotic Factor) needs a real install.

## Real-game smoke (2026-11-16)
Real installs in `C:\GodlyScratch` (SteamCMD, web installs), created through `createServer`, started and stopped through `serverControl` with the pack-derived launch. No `.bat` ran in any of them.
- **Substitution:** Valheim, Palworld and ARK have no pack and no JS definition, so the five were minecraft-vanilla, terraria-vanilla, unturned, avorion and abiotic.
- **Results:**
  - minecraft-vanilla: pass in windowless, hidden and minimized modes (port listened). Windowless stop needed the force-stop after 15 s, as the pack warns.
  - terraria-vanilla: pass in hidden and windowless (port 7777).
  - unturned: pass in hidden. The log shows the world saved on shutdown, which closes the "save on Stop unverified" question.
  - avorion: pass in hidden. Galaxy created and saved.
  - abiotic: pass in hidden. Session created with the pack's name argument, graceful stop.
  - UDP-only games (unturned, avorion, abiotic) cannot be checked with the TCP port probe; they were confirmed by process, log and saved data.
- **Bug found and fixed:** a bare command (`java`) was joined into the install folder, so the launch check failed. `planPack` now resolves it from PATH (test in `tests/unit/packRuntime.test.js`).
- **Not covered:** Linux (exe names unverified), and the creation hook still writes the `.bat` from the JS template.
