# Games still on JS definitions

79 of 88 games have packs. The 9 below stay in `src/server/data/games/<id>.js` until their blocker is handled. Install steps are expressible in pack data (`[[install_step]]`) and run at server creation (`web_install` is still a stub).

## Unconverted

| Game | Blocker |
|---|---|
| wurmunlimited | folder copy conditioned on an enum value (world seeding) |
| squad | Workshop download step, sectionless `Server.cfg` patching |
| hlds, garrysmod, l4d2 | SteamCMD `app_set_config` mod / Workshop collection |
| minecraft-vanilla, terraria, terraria-vanilla | web or zip install, hash checks |
| theisle | install branch (`-beta`) beyond `[install] branch` plus its install flow |

## Install steps (executed at creation)

Packs carrying `[[install_step]]` (copy_if_missing: humanitz, motortown, wreckfest, soulmask incl. DLLs; ini_set: killingfloor, redorchestra). Wreckfest copies once at install, the old code copied per start.

## Known deviations in converted packs

- killingfloor, killingfloor2: no port range check, no window title; kf2 invalid mapCode throws (old code fell back).
- Port relations (motortown `queryPort >= port + 2`) and ports derived from another port are not enforced.
- Telnet save-on-stop hook (`telnetSaveCommand`: empyrion `saveandexit 0`, soulmask `saveworld 1`) is not expressible; the launcher or schema needs a stop-hook field before Stop is safe for these.
- eco, starbound, unturned, medievalengineers, spaceengineers, empyrion: port range checks and some name refusals become fallbacks; unturned drops the path-length warning and name minimum; xml filter escapes apostrophes (`&apos;`); added form fields maxPlayers/worldName where the old code read an undeclared setting.
- Ports declare one proto (atlas, colonysurvival are TCP+UDP in the old defs).
- No port range validation; no derived port defaults (avorion query port = game port + 4 becomes a fixed default).
- avorion: Settings tab path to the server-made `server.ini` is not declarable; typed name that cleans to empty uses the fallback instead of the fixed "Avorion".
- `ids` accepts any digit length (the old code required 5 to 12).
- pixark, dst, astroneer: control characters are removed instead of rejected in some fields; the old `.bat` `quoted()` stripped `"` and doubled `%`, argv passes values through.
- Not carried: window titles, `launch_options` convention (string "true"/"false" is a guess), old defs' `mods`, `mapChoices`, `queryProtocol`, `patchInstalledConfig`, `copyInstalledFiles`, `webInstall`, `requiresEula`; decide before the JS is deleted.
- Linux exe names are unverified.
