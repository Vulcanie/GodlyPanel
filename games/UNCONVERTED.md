# Games still on JS definitions

65 of 89 games have packs. The 24 below stay in `src/server/data/games/<id>.js` until their blocker is handled. Install steps are already expressible in pack data (`[[install_step]]`, validated only); the launcher still has to execute them.

## Install-time steps (pack data validated, executor not built)

| Feature | Games |
|---|---|
| copy-if-missing | humanitz, motortown, wreckfest, wurmunlimited, soulmask (also DLL copy) |
| in-place ini edit | killingfloor, redorchestra, squad (also Workshop download) |
| random secret (`generate`, now supported) | icarus, soulmask |
| SteamCMD `app_set_config` mod / Workshop collection | hlds, garrysmod, l4d2 |
| web or zip install, hash checks | minecraft-vanilla, terraria, terraria-vanilla |
| install branch (`-beta`) | theisle (evrima) |

## Config escaping and Workshop ids (filters and `ids` now exist)

eco, starbound, unturned (File_IDs list), medievalengineers, spaceengineers, empyrion.

## Other

killingfloor2: `start ... /D` line unreadable by the parity harness (pack itself expressible).

## Known deviations in converted packs

- Ports declare one proto (atlas, colonysurvival are TCP+UDP in the old defs).
- No port range validation; no derived port defaults (avorion query port = game port + 4 becomes a fixed default).
- avorion: Settings tab path to the server-made `server.ini` is not declarable; typed name that cleans to empty uses the fallback instead of the fixed "Avorion".
- `ids` accepts any digit length (the old code required 5 to 12).
- pixark, dst, astroneer: control characters are removed instead of rejected in some fields; the old `.bat` `quoted()` stripped `"` and doubled `%`, argv passes values through.
- Not carried: window titles, `launch_options` convention (string "true"/"false" is a guess), old defs' `mods`, `mapChoices`, `queryProtocol`, `patchInstalledConfig`, `copyInstalledFiles`, `webInstall`, `requiresEula`; decide before the JS is deleted.
- Linux exe names are unverified.
