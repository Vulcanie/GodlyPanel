# Games without a pack

The Node server and its JS game definitions are gone (S9). 87 of 88 games have packs; the one below has none, so it cannot be created in 1.0. Install steps are expressible in pack data (`[[install_step]]`) and run at server creation; web downloads are declared with `[install.web]`.

## Not carried into 1.0

| Game | Blocker |
|---|---|
| terraria (tModLoader) | GitHub-release zip install (SHA-256 check, consent) has no pack equivalent yet, so the game cannot be installed from a pack; also: world path written into `serverconfig.txt` as an absolute install path, Workshop mods whose internal names are read from `.tmod` headers into `tmldata/Mods/enabled.json`, dotnet.exe process matching by folder. Planned after 1.0. |

## Install steps (executed at creation)

Packs carrying `[[install_step]]` (workshop_download: l4d2, squad; line_set: squad; copy_if_missing: humanitz, motortown, wreckfest, soulmask incl. DLLs; ini_set: killingfloor, redorchestra). Wreckfest copies once at install, the old code copied per start.

## Known deviations in converted packs

- minecraft-vanilla, terraria-vanilla: `[install.web]` and `requires_eula` are carried and read from the pack by the listing and by creation.

- killingfloor, killingfloor2: no port range check, no window title; kf2 invalid mapCode throws (old code fell back).
- Port relations (motortown `queryPort >= port + 2`) and ports derived from another port are not enforced.
- eco, starbound, unturned, medievalengineers, spaceengineers, empyrion: port range checks and some name refusals become fallbacks; unturned drops the path-length warning and name minimum; xml filter escapes apostrophes (`&apos;`); added form fields maxPlayers/worldName where the old code read an undeclared setting.
- Ports declare one proto (atlas, colonysurvival are TCP+UDP in the old defs).
- No port range validation; no derived port defaults (avorion query port = game port + 4 becomes a fixed default).
- avorion: Settings tab path to the server-made `server.ini` is not declarable; typed name that cleans to empty uses the fallback instead of the fixed "Avorion".
- `ids` accepts any digit length (the old code required 5 to 12).
- pixark, dst, astroneer: control characters are removed instead of rejected in some fields; the old `.bat` `quoted()` stripped `"` and doubled `%`, argv passes values through.
- Not carried: window titles, `launch_options` convention (string "true"/"false" is a guess), old defs' `mods`, `mapChoices`, `queryProtocol`, `patchInstalledConfig`, `copyInstalledFiles`.
- squad: the old per-mod size/Content check is now `expect`; `patchInstalledConfig`/`postWrite` became install steps; a name that cleans to empty falls back to the server name only through `default_from`.
- Linux exe names are unverified.
