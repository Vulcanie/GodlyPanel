# Games still on JS definitions

71 of 89 games have packs. The 18 below stay in `src/server/data/games/<id>.js` until their blocker is handled. Install steps are already expressible in pack data (`[[install_step]]`, validated only); the launcher still has to execute them.

## Install-time steps (pack data validated, executor not built)

| Feature | Games |
|---|---|
| copy-if-missing | humanitz, motortown, wreckfest, wurmunlimited, soulmask (also DLL copy) |
| in-place ini edit | killingfloor, redorchestra, squad (also Workshop download) |
| random secret (`generate`, now supported) | icarus, soulmask |
| SteamCMD `app_set_config` mod / Workshop collection | hlds, garrysmod, l4d2 |
| web or zip install, hash checks | minecraft-vanilla, terraria, terraria-vanilla |
| install branch (`-beta`) | theisle (evrima) |

## Other

killingfloor2: `start ... /D` line unreadable by the parity harness (pack itself expressible).

## Known deviations in converted packs

- Telnet save-on-stop hook (`telnetSaveCommand`: empyrion `saveandexit 0`, soulmask `saveworld 1`) is not expressible; the launcher or schema needs a stop-hook field before Stop is safe for these.
- eco, starbound, unturned, medievalengineers, spaceengineers, empyrion: port range checks and some name refusals become fallbacks; unturned drops the path-length warning and name minimum; xml filter escapes apostrophes (`&apos;`); added form fields maxPlayers/worldName where the old code read an undeclared setting.
- Ports declare one proto (atlas, colonysurvival are TCP+UDP in the old defs).
- No port range validation; no derived port defaults (avorion query port = game port + 4 becomes a fixed default).
- avorion: Settings tab path to the server-made `server.ini` is not declarable; typed name that cleans to empty uses the fallback instead of the fixed "Avorion".
- `ids` accepts any digit length (the old code required 5 to 12).
- pixark, dst, astroneer: control characters are removed instead of rejected in some fields; the old `.bat` `quoted()` stripped `"` and doubled `%`, argv passes values through.
- Not carried: window titles, `launch_options` convention (string "true"/"false" is a guess), old defs' `mods`, `mapChoices`, `queryProtocol`, `patchInstalledConfig`, `copyInstalledFiles`, `webInstall`, `requiresEula`; decide before the JS is deleted.
- Linux exe names are unverified.
