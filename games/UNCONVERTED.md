# Games still on JS definitions

The old `src/server/data/games/*.js` files were deleted at the end of S1 (backup on `origin/main`); only terraria (tModLoader) remains, in `src/server/games/legacy/`.

87 of 88 games have packs. The 1 below stays a JS definition in `src/server/games/legacy/<id>.js` until its blocker is handled. Install steps are expressible in pack data (`[[install_step]]`) and run at server creation (`web_install` is still a logged stub; web downloads are declared with `[install.web]` and run by the existing template-level installer).

## Unconverted

| Game | Blocker |
|---|---|
| terraria (tModLoader) | GitHub-release zip install (`zipInstall`, SHA-256 check, consent), world path written into `serverconfig.txt` as an absolute install path, Workshop mods whose internal names are read from `.tmod` headers into `tmldata/Mods/enabled.json`, dotnet.exe process matching by folder |

## Install steps (executed at creation)

Packs carrying `[[install_step]]` (workshop_download: l4d2, squad; line_set: squad; copy_if_missing: humanitz, motortown, wreckfest, soulmask incl. DLLs; ini_set: killingfloor, redorchestra). Wreckfest copies once at install, the old code copied per start.

## Known deviations in converted packs

- minecraft-vanilla, terraria-vanilla: `[install.web]` and `requires_eula` are carried; the `/templates` listing now reads them from the pack, but creation still runs the download and install from the JS template.

- killingfloor, killingfloor2: no port range check, no window title; kf2 invalid mapCode throws (old code fell back).
- Port relations (motortown `queryPort >= port + 2`) and ports derived from another port are not enforced.
- eco, starbound, unturned, medievalengineers, spaceengineers, empyrion: port range checks and some name refusals become fallbacks; unturned drops the path-length warning and name minimum; xml filter escapes apostrophes (`&apos;`); added form fields maxPlayers/worldName where the old code read an undeclared setting.
- Ports declare one proto (atlas, colonysurvival are TCP+UDP in the old defs).
- No port range validation; no derived port defaults (avorion query port = game port + 4 becomes a fixed default).
- avorion: Settings tab path to the server-made `server.ini` is not declarable; typed name that cleans to empty uses the fallback instead of the fixed "Avorion".
- `ids` accepts any digit length (the old code required 5 to 12).
- pixark, dst, astroneer: control characters are removed instead of rejected in some fields; the old `.bat` `quoted()` stripped `"` and doubled `%`, argv passes values through.
- Not carried: window titles, `launch_options` convention (string "true"/"false" is a guess), old defs' `mods`, `mapChoices`, `queryProtocol`, `patchInstalledConfig`, `copyInstalledFiles`; decide before the JS is deleted.
- squad: the old per-mod size/Content check is now `expect`; `patchInstalledConfig`/`postWrite` became install steps; a name that cleans to empty falls back to the server name only through `default_from`.
- Linux exe names are unverified.
