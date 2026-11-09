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
