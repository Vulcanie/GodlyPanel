# Games still on JS definitions

56 of 89 games have packs. The 33 below stay in `src/server/data/games/<id>.js` until schema v1 grows the feature named next to them. Grouped by the feature that blocks them; this list is the schema extension backlog.

## Install-time steps (SteamCMD, downloads, copy, in-place edits, secrets)

| Feature | Games |
|---|---|
| copy-if-missing | humanitz, motortown, wreckfest, wurmunlimited, soulmask (also DLL copy) |
| in-place ini edit | killingfloor, redorchestra, squad (also Workshop download) |
| random secret (generated password) | icarus, soulmask |
| SteamCMD `app_set_config` mod / Workshop collection | hlds, garrysmod, l4d2 |
| web or zip install, hash checks | minecraft-vanilla, terraria, terraria-vanilla |
| install branch (`-beta`) | theisle (evrima) |

## Config escaping and file shapes

| Feature | Games |
|---|---|
| JSON config with escaping | armareforger, colonysurvival, eco, starbound, unturned (File_IDs list) |
| no trailing newline | starrupture, dst (cluster_token.txt) |
| XML / YAML escaping | medievalengineers, spaceengineers, empyrion |
| Workshop id list expansion into files | avorion (modconfig.lua), dst, unturned |

## Argument and field shapes

| Feature | Games |
|---|---|
| replace characters (not just strip) | assettocorsa (`;` and `=` become a space), avorion (spaces to `_`), pixark (spaces to `_`) |
| conditional segment inside one argv element | atlas, pixark |
| AND of two conditions | astroneer |
| `start ... /D` line unreadable by the parity harness (pack itself expressible) | killingfloor2 |

## Not carried by any pack yet (all converted games)

`processName`, `windowMode`, `estimatedInstallBytes`, `postWrite` warnings, the launch-options form, implicit ports, one proto per port (TCP+UDP games declare UDP only), backup `exclude`, port range validation, sanitising of `default_from` fallbacks. Decide per item whether the pack schema or the loader carries it before the old JS is deleted.
