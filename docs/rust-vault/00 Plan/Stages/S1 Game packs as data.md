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
1. **Survey** (Haiku): for each of `src/server/data/games/*.js` list which exports exist, whether `buildStartScript`/`buildConfigFile`/`buildServerEntry` contain real logic (loops, conditionals beyond field substitution), and special helpers. Output: `01 Inventory/game-defs-survey.md`. Gives the D-06 (Lua) answer.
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
