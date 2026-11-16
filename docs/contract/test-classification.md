# Test classification for the Rust parity oracle

Scope: `tests/api/*.test.js` (73 files) and `tests/unit/*.test.js` (186 files). Helpers in `tests/helpers/` were read only where a test imports them. `tests/desktop`, `tests/ui`, `tests/real` and `tests/clean-machine` are not classified here.

## Classes

- **HTTP-ready**: an API test that starts the panel with `startInstance()` from `tests/helpers/instance.js` and talks to it only through the `Api` client. It can run against any binary through `GP_TEST_BINARY`.
- **IN-PROCESS**: an API test that runs the Express app inside the test process (`startInProcess()` from `tests/helpers/inprocess.js`, driven with supertest). It must be converted to HTTP before it can target a binary.
- **PORT-LOGIC**: a unit test of pure or near-pure server logic that the Rust port must reimplement. It needs an equivalent Rust test or shared fixtures.
- **NODE-ONLY**: a unit test of Node, Electron, PowerShell, packaging or UI code. It is deleted or replaced, not ported.
- **UNSURE**: the reason is given in the row.

## Summary

| class | count |
|---|---:|
| HTTP-ready | 56 |
| IN-PROCESS | 16 |
| PORT-LOGIC | 175 |
| NODE-ONLY | 9 |
| UNSURE | 3 |
| **total** | **259** |

Per folder:

| folder | HTTP-ready | IN-PROCESS | PORT-LOGIC | NODE-ONLY | UNSURE | files |
|---|---:|---:|---:|---:|---:|---:|
| tests/api | 56 | 16 | 0 | 1 | 0 | 73 |
| tests/unit | 0 | 0 | 175 | 8 | 3 | 186 |

Notes on the harness:
- `startInstance()` and `startInProcess()` are never used in the same file.
- Four API files do not use either helper directly. Three of them (`recovery`, `recoveryLoop`, `recoveryOff`) go through `bootRecovery()` in `tests/helpers/recoveryFixture.js`, which calls `startInstance()`, so they count as HTTP-ready. The fourth, `applyUpdateScript`, runs a PowerShell script and is NODE-ONLY.

## tests/api (73 files)

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| activitySearch.test.js | HTTP-ready | Activity log search route | Only the harness is imported. |
| appearance.test.js | HTTP-ready | Panel appearance settings and image uploads | Builds PNG/JPEG uploads with `helpers/images.js`. |
| applyUpdateScript.test.js | NODE-ONLY | `resources/scripts/apply-update.ps1` (PowerShell updater) | Runs the real PowerShell script against a renamed node.exe. `windowsOnly`. Does not start the panel. |
| asaSeparateConfigs.test.js | HTTP-ready | ARK: Survival Ascended separate config files; `services/perServerConfig.js` | Imports `perServerConfig` dynamically. `windowsOnly`. |
| auditTrail.test.js | IN-PROCESS | Audit feed; `services/auditFeed.js`, `services/activityLog.js`, `config/secretsStore.js` | Opens an HTTP stream from the feed. |
| auth.test.js | HTTP-ready | Login and authentication | Harness only. |
| autostart.test.js | HTTP-ready | Autostart when the panel boots | Starts a stand-in game process (`makeFakeGame`). |
| backupArk.test.js | HTTP-ready | ARK backups; `util/launchOptions.js` | Imports `optionValue`. |
| backupExclusions.test.js | HTTP-ready | Backup exclusion rules | Runs the system `tar.exe` through `execFileSync`. Real OS tool. |
| backupMinecraft.test.js | HTTP-ready | Minecraft backups; `services/backupService.js` | Imports `propertyValue` (pure helper) from src, so it needs a fixture before it can target a binary. Starts a stand-in game. |
| backupSkip.test.js | HTTP-ready | Backup skipping while a server runs | Starts a stand-in game. |
| backups.test.js | HTTP-ready | Backup create, list and restore; `util/tarZip.js` | Imports `listZip`/`listArchive` from src. `windowsOnly`. Spawns a child process. Starts a stand-in game. |
| communityInvite.test.js | HTTP-ready | Community invite links | Harness only. |
| communityInviteExpired.test.js | HTTP-ready | Community invite expiry | Harness only. |
| communityListenerLimits.test.js | IN-PROCESS | Community listener connection limits; `services/communityListener.js` | Imports the listener module directly. Opens real TCP sockets (`net`). |
| communityPack.test.js | IN-PROCESS | Community pack sharing; `services/packShare.js`, `services/modLock.js`, `services/communityListener.js` | Imports three src modules. Uses `adm-zip` and a local HTTP server. |
| communityView.test.js | HTTP-ready | Community view page on the community listener | Real TCP listener on a free port. No game process. |
| configBom.test.js | HTTP-ready | Config file byte-order-mark handling | Harness only. |
| consoleScope.test.js | IN-PROCESS | Per-role console command scope; `data/roleStore.js`, `data/userStore.js` | Uses a TCP stand-in that records every command sent to it (`net`). |
| creation.test.js | HTTP-ready | Server creation from a game template | Harness only. |
| creationJobs.test.js | HTTP-ready | Creation job queue | Harness only. Polls with `sleep`. |
| destinationAlerts.test.js | IN-PROCESS | Backup destination alerts; `services/notifier.js`, `services/backupDestinations.js`, `config/secretsStore.js` | Imports three src modules. Uses a local HTTP webhook and also starts a stand-in game (`makeFakeGame`), so it spawns a real process. |
| discordAddress.test.js | IN-PROCESS | Discord dashboard address; `services/pollingService.js` (`buildServerDashboard`) | Imports one src module. |
| discordBot.test.js | HTTP-ready | Discord bot commands | Uses `startFakeDiscord` (local network stand-in). Starts a stand-in game. |
| exportBundle.test.js | HTTP-ready | Server export bundle | Starts a stand-in game. |
| files.test.js | IN-PROCESS | File manager routes; `routes/files.js`, `data/userStore.js`, `data/roleStore.js` | Imports the route module directly. Uses `adm-zip` and supertest. |
| foreignProcess.test.js | HTTP-ready | Detecting a server process the panel did not start | Real OS processes (`spawn`, `execFileSync`). Starts a stand-in game. |
| history.test.js | HTTP-ready | Update and activity history | Harness only. |
| hang.test.js | HTTP-ready | Hung server detection | Starts a stand-in game. |
| importBundle.test.js | HTTP-ready | Server bundle import | `windowsOnly`. Starts a stand-in game. |
| launchOptions.test.js | HTTP-ready | Launch options editor | Harness only. |
| lifecycle.test.js | HTTP-ready | Start, stop and restart of a server | Starts a stand-in game. Real processes. |
| manage.test.js | HTTP-ready | Server management and presets; `services/presetService.js` | Imports `keepIdentity` from src. Starts a stand-in game. |
| metrics.test.js | HTTP-ready | Metrics endpoints | Starts a stand-in game. |
| minecraftOps.test.js | IN-PROCESS | Minecraft ops and player admin; `services/pollingService.js`, `services/playerAdmin.js` | Imports two src modules. Starts a stand-in process with `runStandIn` and uses `net`. |
| mods.test.js | HTTP-ready | Mod install and listing; `services/modService.js`, `util/tarZip.js` | Imports `createZip` and `parseThunderstoreRef` from src. Starts a stand-in game. |
| motd.test.js | HTTP-ready | Message of the day settings | Harness only. |
| network.test.js | HTTP-ready | Network and port reporting | Starts a stand-in game. |
| offsite.test.js | HTTP-ready | Offsite backup to S3 | Uses `startFakeS3` (local network stand-in). Starts a stand-in game. |
| panelUpdate.test.js | HTTP-ready | Panel self-update check; `util/releaseVersions.js` | Imports `compareVersions` and `checksumFromNotes`. Local HTTP release feed. |
| panelUpdateTrust.test.js | IN-PROCESS | Trust checks for panel releases | Mocks outbound HTTP with undici `MockAgent`. No src import. |
| passwordChange.test.js | HTTP-ready | Password change | Harness only. |
| playerAdmin.test.js | HTTP-ready | Player admin (kick and ban) | Starts a stand-in game and reads its log. |
| portDefaults.test.js | HTTP-ready | Default port assignment | Harness only. |
| ports.test.js | HTTP-ready | Port allocation and conflicts | Starts stand-in processes with `runStandIn` and uses real sockets (`net`). |
| preferences.test.js | HTTP-ready | User preferences | Harness only. |
| publicAddress.test.js | HTTP-ready | Public address setting | No game process. |
| rconRotation.test.js | HTTP-ready | RCON password rotation | Starts stand-in processes with `runStandIn`, real TCP. |
| recovery.test.js | HTTP-ready | Crash recovery; `helpers/recoveryFixture.js` | Goes through `bootRecovery()` (which calls `startInstance`). Stand-in games. Real-time waits (up to 90 s). |
| recoveryLoop.test.js | HTTP-ready | Crash-restart loop cap | Same fixture as `recovery`. |
| recoveryOff.test.js | HTTP-ready | Recovery disabled | Same fixture as `recovery`. |
| removal.test.js | HTTP-ready | Server removal | Starts stand-in processes with `runStandIn`. |
| roleRoutes.test.js | IN-PROCESS | Role routes; `data/roleStore.js`, `data/userStore.js` | Imports both stores directly. |
| roles.test.js | IN-PROCESS | Roles; `data/roleStore.js`, `data/userStore.js` | Imports both stores directly. |
| schedules.test.js | HTTP-ready | Scheduled tasks | Starts a stand-in game. Real-time waits. |
| scopedAccess.test.js | IN-PROCESS | Access scoped to one server; `services/windowlessLauncher.js`, `services/activityLog.js` | Imports two src modules. Local HTTP server. |
| secretsLocation.test.js | HTTP-ready | Location and ACL of the secrets file | `windowsOnly`. Runs `attrib.exe` and `icacls.exe` (real OS). |
| selfUpdate.test.js | HTTP-ready | Panel self-update through the desktop app; `util/tarZip.js` | Uses `ipc: true`, which `startInstance` refuses when `GP_TEST_BINARY` is set, so it cannot run against another binary yet. Imports `createZip` from src. Starts a stand-in game. |
| serverLocations.test.js | HTTP-ready | Server folder locations | Harness only. |
| servers.test.js | HTTP-ready | Server list create, read, update, delete | Starts stand-in processes with `runStandIn`. |
| sessionLabel.test.js | HTTP-ready | Session labels | No game process. |
| sessionStreams.test.js | HTTP-ready | Server-sent event session streams | No game process. |
| sessions.test.js | IN-PROCESS | Login sessions and JWT; `services/sessionStore.js`, `data/userStore.js`, `config/secretsStore.js` | Imports three src modules. Uses `jsonwebtoken`. |
| setup.test.js | HTTP-ready | First-run setup | Harness only. |
| sharedSaves.test.js | HTTP-ready | Shared save folders; `util/launchOptions.js` | Imports `flagValue`. |
| signedUpdates.test.js | HTTP-ready | Signed update manifests; `util/updateSignature.js` | Uses `ipc: true`, so it cannot run against another binary yet. Imports `generateSigningKey` and `signManifest` into the test process. Starts the panel only. |
| tags.test.js | HTTP-ready | Server tags | Harness only. |
| updateSafety.test.js | HTTP-ready | Update safety and health watch | Starts a stand-in game. |
| uploadsAndLimits.test.js | IN-PROCESS | Upload size limits; `services/artService.js` | Imports `artService`. Uses `adm-zip`. |
| valheimConfig.test.js | HTTP-ready | Valheim configuration | Harness only. |
| visibility.test.js | HTTP-ready | Server visibility | Starts a stand-in game. Local HTTP. |
| webInstall.test.js | IN-PROCESS | Web installer; `services/webInstall.js`, `data/gameTemplates.js` | Replaces network dependencies through the `webDeps` injection point. |
| zipInstall.test.js | IN-PROCESS | Zip install; `services/zipInstall.js`, `data/gameTemplates.js` | Imports two src modules. |

## tests/unit (186 files)

Grouped by subject area. Every row is PORT-LOGIC unless the class column says otherwise.

### Game definitions (88 files)

Each `game-<name>.test.js` checks `src/server/data/games/<name>.js` (the game's config text, launch rules, login-token cleanup and port rules). Flags in the notes column apply to the row.

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| game-abiotic.test.js | PORT-LOGIC | games/abiotic.js | Builds launch via `batchLaunch.deriveLaunch` and `windowlessLauncher` (Windows .bat or cmd launch). |
| game-acc.test.js | PORT-LOGIC | games/acc.js | |
| game-ageofchivalry.test.js | PORT-LOGIC | games/ageofchivalry.js | Loads every game module from the folder (readdirSync scan). |
| game-arma3.test.js | PORT-LOGIC | games/arma3.js | Loads every game module from the folder (readdirSync scan). |
| game-armareforger.test.js | PORT-LOGIC | games/armareforger.js | |
| game-assettocorsa.test.js | PORT-LOGIC | games/assettocorsa.js | |
| game-astroneer.test.js | PORT-LOGIC | games/astroneer.js | Builds launch via `batchLaunch.deriveLaunch` (Windows launch). |
| game-atlas.test.js | PORT-LOGIC | games/atlas.js | Loads every game module from the folder (readdirSync scan). |
| game-ats.test.js | PORT-LOGIC | games/ats.js | Also imports `games/ets2.js`. |
| game-avorion.test.js | PORT-LOGIC | games/avorion.js | Uses `batchLaunch`, `cmdSafe`, `serverProcesses.classify`, `util/scriptPorts.detectFromScript` (Windows launch and process classification). |
| game-ballisticoverkill.test.js | PORT-LOGIC | games/ballisticoverkill.js | |
| game-bannerlord.test.js | PORT-LOGIC | games/bannerlord.js | |
| game-barotrauma.test.js | PORT-LOGIC | games/barotrauma.js | |
| game-battalionlegacy.test.js | PORT-LOGIC | games/battalionlegacy.js | Loads every game module from the folder (readdirSync scan). |
| game-blackmesa.test.js | PORT-LOGIC | games/blackmesa.js | Loads every game module from the folder (readdirSync scan). |
| game-bladesymphony.test.js | PORT-LOGIC | games/bladesymphony.js | |
| game-brainbread2.test.js | PORT-LOGIC | games/brainbread2.js | |
| game-chivalry.test.js | PORT-LOGIC | games/chivalry.js | |
| game-colonysurvival.test.js | PORT-LOGIC | games/colonysurvival.js | |
| game-counterstrike2.test.js | PORT-LOGIC | games/counterstrike2.js | |
| game-craftopia.test.js | PORT-LOGIC | games/craftopia.js | Loads every game module from the folder (readdirSync scan). |
| game-css.test.js | PORT-LOGIC | games/css.js | |
| game-dayofdragons.test.js | PORT-LOGIC | games/dayofdragons.js | Loads every game module from the folder (readdirSync scan). |
| game-dayofinfamy.test.js | PORT-LOGIC | games/dayofinfamy.js | |
| game-dods.test.js | PORT-LOGIC | games/dods.js | Loads every game module from the folder (readdirSync scan). |
| game-doubleaction.test.js | PORT-LOGIC | games/doubleaction.js | Loads every game module from the folder (readdirSync scan). |
| game-dst.test.js | PORT-LOGIC | games/dst.js | Builds launch via `batchLaunch.deriveLaunch`. Also uses `portRules.blockLayout`. |
| game-dystopia.test.js | PORT-LOGIC | games/dystopia.js | Loads every game module from the folder (readdirSync scan). |
| game-eco.test.js | PORT-LOGIC | games/eco.js | |
| game-empires.test.js | PORT-LOGIC | games/empires.js | Loads every game module from the folder (readdirSync scan). |
| game-empyrion.test.js | PORT-LOGIC | games/empyrion.js | Loads every game module from the folder (readdirSync scan). |
| game-ets2.test.js | PORT-LOGIC | games/ets2.js | Also imports `games/ats.js`. |
| game-fof.test.js | PORT-LOGIC | games/fof.js | Loads every game module from the folder (readdirSync scan). |
| game-garrysmod.test.js | PORT-LOGIC | games/garrysmod.js | |
| game-hl2dm.test.js | PORT-LOGIC | games/hl2dm.js | |
| game-hlds.test.js | PORT-LOGIC | games/hlds.js | Loads every game module from the folder (readdirSync scan). |
| game-humanitz.test.js | PORT-LOGIC | games/humanitz.js | Loads every game module from the folder (readdirSync scan). |
| game-hurtworld.test.js | PORT-LOGIC | games/hurtworld.js | |
| game-hyperchargeunboxed.test.js | PORT-LOGIC | games/hyperchargeunboxed.js | Loads every game module from the folder (readdirSync scan). |
| game-icarus.test.js | PORT-LOGIC | games/icarus.js | Uses `batchLaunch`, `cmdSafe` (Windows launch). |
| game-insurgency.test.js | PORT-LOGIC | games/insurgency.js | Loads every game module from the folder (readdirSync scan). |
| game-insurgencysandstorm.test.js | PORT-LOGIC | games/insurgencysandstorm.js | |
| game-iosoccer.test.js | PORT-LOGIC | games/iosoccer.js | Loads every game module from the folder (readdirSync scan). |
| game-killingfloor.test.js | PORT-LOGIC | games/killingfloor.js | |
| game-killingfloor2.test.js | PORT-LOGIC | games/killingfloor2.js | |
| game-l4d.test.js | PORT-LOGIC | games/l4d.js | |
| game-l4d2.test.js | PORT-LOGIC | games/l4d2.js | Calls `downloadAddons` (real download function). The file has no local stand-in server, so it needs the network or a check. |
| game-medievalengineers.test.js | PORT-LOGIC | games/medievalengineers.js | Checks the `GAME_MODULES` registry in `games/index.js`. |
| game-militaryconflictvietnam.test.js | PORT-LOGIC | games/militaryconflictvietnam.js | Loads every game module from the folder (readdirSync scan). |
| game-minecraft-vanilla.test.js | PORT-LOGIC | games/minecraft-vanilla.js | Imports `webResolvers.mojangServerJar` (download URL resolver). |
| game-miscreated.test.js | PORT-LOGIC | games/miscreated.js | Loads every game module from the folder (readdirSync scan). |
| game-mordhau.test.js | PORT-LOGIC | games/mordhau.js | |
| game-motortown.test.js | PORT-LOGIC | games/motortown.js | Loads every game module from the folder (readdirSync scan). |
| game-necesse.test.js | PORT-LOGIC | games/necesse.js | Uses `batchLaunch`, `cmdSafe`, `serverProcesses.classify`, `scriptPorts.detectFromScript`. |
| game-nmrih.test.js | PORT-LOGIC | games/nmrih.js | Loads every game module from the folder (readdirSync scan). |
| game-ns2.test.js | PORT-LOGIC | games/ns2.js | |
| game-nucleardawn.test.js | PORT-LOGIC | games/nucleardawn.js | Loads every game module from the folder (readdirSync scan). |
| game-ohd.test.js | PORT-LOGIC | games/ohd.js | |
| game-pixark.test.js | PORT-LOGIC | games/pixark.js | Checks the `GAME_MODULES` registry in `games/index.js`. |
| game-pvkii.test.js | PORT-LOGIC | games/pvkii.js | Loads every game module from the folder (readdirSync scan). |
| game-redorchestra.test.js | PORT-LOGIC | games/redorchestra.js | |
| game-risingstorm2.test.js | PORT-LOGIC | games/risingstorm2.js | |
| game-risingworld.test.js | PORT-LOGIC | games/risingworld.js | |
| game-scpsl.test.js | PORT-LOGIC | games/scpsl.js | |
| game-scum.test.js | PORT-LOGIC | games/scum.js | |
| game-soulmask.test.js | PORT-LOGIC | games/soulmask.js | Uses `batchLaunch`, `cmdSafe` (Windows launch). |
| game-spaceengineers.test.js | PORT-LOGIC | games/spaceengineers.js | Builds launch via `batchLaunch.deriveLaunch`. |
| game-squad.test.js | PORT-LOGIC | games/squad.js | Calls `downloadMods` (real download function). No local stand-in in the file. |
| game-starbound.test.js | PORT-LOGIC | games/starbound.js | |
| game-starrupture.test.js | PORT-LOGIC | games/starrupture.js | |
| game-stationeers.test.js | PORT-LOGIC | games/stationeers.js | |
| game-stormworks.test.js | PORT-LOGIC | games/stormworks.js | |
| game-survivethenights.test.js | PORT-LOGIC | games/survivethenights.js | Loads every game module from the folder (readdirSync scan). |
| game-svencoop.test.js | PORT-LOGIC | games/svencoop.js | |
| game-teamfortress2.test.js | PORT-LOGIC | games/teamfortress2.js | |
| game-terraria-vanilla.test.js | PORT-LOGIC | games/terraria-vanilla.js | Imports `webInstall.describeWebExtras`. |
| game-terraria.test.js | PORT-LOGIC | games/terraria.js | Calls `downloadMods` (real download function). Uses `batchLaunch`, `cmdSafe`, `serverProcesses`, `zipInstall.checkSpec`. |
| game-tf2classified.test.js | PORT-LOGIC | games/tf2classified.js | Loads every game module from the folder (readdirSync scan). |
| game-theforest.test.js | PORT-LOGIC | games/theforest.js | |
| game-thefront.test.js | PORT-LOGIC | games/thefront.js | Loads every game module from the folder (readdirSync scan). |
| game-theisle.test.js | PORT-LOGIC | games/theisle.js | Builds launch via `batchLaunch.deriveLaunch`. |
| game-towerunite.test.js | PORT-LOGIC | games/towerunite.js | Loads every game module from the folder (readdirSync scan). |
| game-unturned.test.js | PORT-LOGIC | games/unturned.js | Builds launch via `batchLaunch.deriveLaunch`. |
| game-vein.test.js | PORT-LOGIC | games/vein.js | Checks the `GAME_MODULES` registry. Uses `batchLaunch`, `cmdSafe`. |
| game-warfork.test.js | PORT-LOGIC | games/warfork.js | |
| game-wreckfest.test.js | PORT-LOGIC | games/wreckfest.js | |
| game-wurmunlimited.test.js | PORT-LOGIC | games/wurmunlimited.js | |
| game-zps.test.js | PORT-LOGIC | games/zps.js | |

### Process control, launching and the Windows host

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| apiSupervisor.test.js | NODE-ONLY | `electron/main/apiSupervisor.cjs` (desktop app supervising the panel process) | Electron code. |
| batchLaunch.test.js | PORT-LOGIC | `services/batchLaunch.js` (`deriveLaunch`, Windows .bat launch) | |
| cmdSafe.test.js | PORT-LOGIC | `services/windowlessLauncher.js` (`cmdSafe`, cmd.exe quoting) | Must be reproduced exactly if the Rust port still launches through cmd. |
| folderCheck.test.js | PORT-LOGIC | `services/folderCheck.js` (`inspectFolder`) | |
| lockDownDataDir.test.js | PORT-LOGIC | `util/lockDownDataDir.js` (ACL lock of the data folder) | Real OS: runs `icacls.exe` and reads SIDs. |
| processCheck.test.js | PORT-LOGIC | `services/processCheck.js` (`checkProcess`, `sameImage`) | Real OS: spawns a copied node.exe as a stand-in process. |
| readJson.test.js | PORT-LOGIC | `util/atomicJson.js` (`readJson`) with `lockDownDataDir.currentUserSid` | Real OS: runs `icacls.exe` and reads the current SID. |
| removalPlan.test.js | PORT-LOGIC | `services/serverRemoval.js` (`planRemoval`) | |
| schedulerReenable.test.js | PORT-LOGIC | `services/scheduler.js` and `data/serverStore.js` (re-enable after restart) | |
| serverOps.test.js | PORT-LOGIC | `services/serverOps.js` (`runOperation`, `runDetached`, `BusyError`) | |
| serverProcesses.test.js | PORT-LOGIC | `services/serverProcesses.js` (find and classify a server's own programs) | Real OS process lookup, faked where the test needs it. |
| stopGrace.test.js | PORT-LOGIC | `services/serverControl.js` (`stopGraceMs`) | |
| telnetSave.test.js | PORT-LOGIC | `services/serverControl.js` (`sendTelnetSave`) | Local TCP stand-in (`net`). |

### Backups, archives, bundles and imports

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| archiveFormats.test.js | PORT-LOGIC | `util/archiveFormats.js` and `util/tarZip.js` | Real OS: runs the `tar` binary through `execFile`. |
| backupFormat.test.js | PORT-LOGIC | `services/backupService.js`, `services/backupDestinations.js`, `util/tarZip.js`, `data/serverOptions.js` | `windowsOnly`. |
| backupRetention.test.js | PORT-LOGIC | `services/backupService.js` (`applyRetention`, `pickRetained`) | |
| bundleImport.test.js | PORT-LOGIC | `services/bundleImport.js`, `services/serverBundle.js` | `windowsOnly`. Imports many src modules (planImport, importServer). |
| bundleUploads.test.js | PORT-LOGIC | `services/bundleUploads.js` (staged uploads) | |
| exportJobs.test.js | PORT-LOGIC | `services/exportJobs.js`, `services/serverBundle.js` | `windowsOnly`. |
| importJobs.test.js | PORT-LOGIC | `services/importJobs.js`, `services/sseHub.js` | |
| serverBundle.test.js | PORT-LOGIC | `services/serverBundle.js` (export) | Real OS: spawns a child process and runs `fsutil` (Windows). `windowsOnly`. |
| subsistenceBackup.test.js | PORT-LOGIC | `data/backupTemplates.js` | |
| tarNames.test.js | PORT-LOGIC | `util/tarZip.js` (`createZip`, `extractZip`) | |

### Mods, modpacks and mod sources

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| clientOnlyMods.test.js | PORT-LOGIC | `services/modpackService.js` (`isClientOnly`, `resolveAndDownloadMods`) | Local HTTP stand-in for the CurseForge API. |
| clientPack.test.js | PORT-LOGIC | `services/clientPack.js`, `services/modService.js`, `services/modLock.js` | |
| curseforgeSource.test.js | PORT-LOGIC | `services/modSources/` (CurseForge provider) | Local HTTP stand-in. |
| githubSource.test.js | PORT-LOGIC | `services/modSources/` (GitHub provider) | Local HTTP stand-in. |
| modArchiveLimits.test.js | PORT-LOGIC | `services/modService.js` (`installUpload`, archive limits) | `windowsOnly`. |
| modLock.test.js | PORT-LOGIC | `services/modLock.js` | |
| modSourceInstaller.test.js | PORT-LOGIC | `services/modSources/installer.js` | `windowsOnly`. Local HTTP stand-in. |
| modSources.test.js | PORT-LOGIC | `services/modSources/index.js` (`detectSource`, provider registry) | Local HTTP stand-in. |
| modTemplates.test.js | PORT-LOGIC | `data/modTemplates.js`, `services/modService.js` | |
| modUpdates.test.js | PORT-LOGIC | `services/modUpdates.js`, `services/modRecord.js` | Local HTTP stand-in. |
| modpackSafety.test.js | PORT-LOGIC | modpack zip safety (`services/modpackService.js`) | Local HTTP stand-in. Builds hostile zips (zlib). |
| modrinthSource.test.js | PORT-LOGIC | `services/modSources/` (Modrinth provider) | Local HTTP stand-in. |
| netGuard.test.js | PORT-LOGIC | `services/modSources/netGuard.js` (`isPrivateAddress`, `guardedFetch`) | Tests the private-address guard for outbound fetches. |
| packShare.test.js | PORT-LOGIC | `services/packShare.js` | |
| steamBranch.test.js | PORT-LOGIC | `util/steamBranch.js` (SteamCMD branch args) | |
| updateSignature.test.js | PORT-LOGIC | `util/updateSignature.js`, `shared/updateKey.js` | Real OS: runs `scripts/sign-update.mjs` as a child process. Signing scheme must match in Rust. |

### Ports, networking and remote control

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| cloudflared.test.js | PORT-LOGIC | `services/cloudflared.js`, `services/communityListener.js` (`hostAllowed`) | Pure text parsing. |
| conanRcon.test.js | PORT-LOGIC | `services/rconClient.js` (`withRcon`) | Local TCP stand-in (`net`). |
| firewall.test.js | PORT-LOGIC | `services/firewallCheck.js` (`portCovered`, `evaluateFirewall`, `ruleCommands`) | Generates Windows firewall commands. Does not run them. |
| lanOnly.test.js | PORT-LOGIC | `middleware/lanOnly.js`, `middleware/auth.js` (`normaliseIp`) | |
| palworldRcon.test.js | PORT-LOGIC | `services/rconClient.js` (`withRcon`) | Local TCP stand-in. |
| portProbe.test.js | PORT-LOGIC | `util/portProbe.js` (`portBusy`) | Real OS: binds real TCP and UDP sockets. |
| portRules.test.js | PORT-LOGIC | `data/portRules.js`, `data/gameTemplates.js` | |
| publicAddress.test.js | PORT-LOGIC | `util/publicAddress.js`, `services/serverAddresses.js` | |
| rconReplies.test.js | PORT-LOGIC | `services/pollingService.js` (`parseRconPlayers`), `services/rconClient.js` | Local TCP stand-in. |
| s3Client.test.js | PORT-LOGIC | `services/s3Client.js` | Uses `startFakeS3` (local HTTP stand-in). |
| sameOrigin.test.js | PORT-LOGIC | `middleware/sameOrigin.js` | |
| sseBackpressure.test.js | PORT-LOGIC | `services/sseHub.js` | In-memory. |
| sseFilters.test.js | PORT-LOGIC | `services/activityLog.js`, `services/backupService.js`, `data/roleStore.js` (visibility filters) | |
| tailscale.test.js | PORT-LOGIC | `services/tailscale.js`, `middleware/lanOnly.js` | |
| telnetClean.test.js | PORT-LOGIC | `services/telnetClient.js` (`cleanTelnetOutput`) | Pure text. |

### Auth, roles and permissions

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| commandScope.test.js | PORT-LOGIC | `services/commandScope.js`, `data/roleStore.js` | |
| describeAccess.test.js | PORT-LOGIC | `middleware/permissions.js` (`describeAccess`), `data/permissionCatalog.js` | |
| discordRole.test.js | PORT-LOGIC | `util/discordRole.js`, `services/discordCommands.js` (`isAdminMember`) | |
| passwordRules.test.js | PORT-LOGIC | `util/passwordRules.js` | |
| permissions.test.js | PORT-LOGIC | `middleware/permissions.js`, `data/permissionCatalog.js`, `data/roleStore.js` | |
| playerAdminCaps.test.js | PORT-LOGIC | `services/playerAdmin.js` (capabilities, kick) | |
| roleStore.test.js | PORT-LOGIC | `data/roleStore.js` | |
| userStoreRoles.test.js | PORT-LOGIC | `data/userStore.js`, `data/roleStore.js` | |

### Configuration, launch options and properties

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| configSchema.test.js | PORT-LOGIC | `config/configSchema.js` (`DEFAULTS`, `FIELD_SPECS`, `coerceConfig`) | |
| perServerConfig.test.js | PORT-LOGIC | `services/perServerConfig.js`, `data/configSync.js` | `windowsOnly`. |
| properties.parsing.test.js | PORT-LOGIC | Property-based: `util/launchOptions.js`, `util/releaseVersions.js`, `services/windowlessLauncher.js`, `util/passwordRules.js` | Uses fast-check (`helpers/fc.js`). |
| properties.paths.test.js | PORT-LOGIC | Property-based: `util/safePath.js`, `util/tarZip.js` (`unsafeEntries`) | Uses fast-check. |
| properties.safety.test.js | PORT-LOGIC | Property-based: `services/logService.js` (redaction), `util/imageMeta.js`, `services/batchLaunch.js` | Uses fast-check. Also loads `ui/src/utils/lineDiff.js` from the UI folder. |
| properties.schedule.test.js | PORT-LOGIC | Property-based: `services/schedule.js` | Uses fast-check. |
| redact.test.js | PORT-LOGIC | `services/logService.js` (`redactSecrets`) | |
| templateConfigs.test.js | PORT-LOGIC | `data/gameTemplates.js` | |

### Scheduling, countdown and crash policy

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| countdown.test.js | PORT-LOGIC | `services/scheduler.js` (`runCountdown`) | |
| crashPolicy.test.js | PORT-LOGIC | `services/crashPolicy.js` | |
| schedule.test.js | PORT-LOGIC | `services/schedule.js` (`nextDaily`, `dueAt`, `decide`, `validateTask`) | |

### Players, metrics and stats

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| metrics.test.js | PORT-LOGIC | `services/metrics.js` | |
| playerNames.test.js | PORT-LOGIC | `services/pollingService.js` (`playerNames`), `services/valheimPlayers.js` | |
| playerStats.test.js | PORT-LOGIC | `services/playerStats.js` (`computeStats`) | |
| playerTrackerNames.test.js | PORT-LOGIC | `services/playerTracker.js` | |
| serverResourceMatch.test.js | PORT-LOGIC | `services/serverResourceStats.js` (`findMatches`) | |

### Updates, history and downloads

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| downloadVerified.test.js | PORT-LOGIC | `util/downloadVerified.js` | |
| updateHistory.test.js | PORT-LOGIC | `services/updateHistory.js` | |
| updateSafety.test.js | PORT-LOGIC | `services/updateSafety.js` (`beforeUpdateEnabled`, `watchHealth`), `services/pollingService.js` (`serverStatus`) | |
| zipInstall.test.js | PORT-LOGIC | `services/zipInstall.js` (`checkSpec`), `util/tarZip.js` | |
| webInstall.test.js | PORT-LOGIC | `services/webInstall.js`, `services/webResolvers.js` | Resolver logic for web installs. |

### Miscellaneous features

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| buildTracker.test.js | PORT-LOGIC | `services/buildTracker.js` (`readInstalledBuild`) | |
| cloneRewrite.test.js | PORT-LOGIC | `services/cloneService.js` (`rewriteStrings`) | |
| fileManager.test.js | PORT-LOGIC | `services/fileManager.js`, `paths.js`, `data/serverStore.js` | Server file manager logic. |
| imageMeta.test.js | PORT-LOGIC | `util/imageMeta.js` (`sniffImage`, `describeFit`) | |
| motd.test.js | PORT-LOGIC | `services/motdService.js` (`MOTD_ADAPTERS`) | |

### NODE-ONLY (8 unit files)

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| auditProd.test.js | NODE-ONLY | `scripts/audit-prod.mjs` (npm production audit) | Repo tooling. |
| docLinks.test.js | NODE-ONLY | `scripts/check-doc-links.mjs` (run through `spawnSync`) | Repo docs tooling. |
| electronUrlRules.test.js | NODE-ONLY | `electron/main/urlRules.cjs` (desktop window address rules) | Electron. |
| guides.test.js | NODE-ONLY | `docs/` guides generated from `ui/src` help text (`npm run build:guides`) | Runs the build through `spawnSync`. Depends on the UI. |
| i18nKeys.test.js | NODE-ONLY | `scripts/i18n-check.mjs` (UI strings) | UI tooling. |
| lineDiff.test.js | NODE-ONLY | `ui/src/utils/lineDiff.js` | UI code. |
| measureCompression.test.js | NODE-ONLY | `scripts/measure-compression.mjs` | Repo tooling. |

### UNSURE (3 unit files)

| File | Class | Subject (src module / feature) | Notes |
|---|---|---|---|
| contractRoutes.test.js | UNSURE | `scripts/contract-routes.mjs` (generates `docs/contract/routes.md`) | It walks the live Express 4 router stack. The Rust server must match the route list it writes, but the generator only works while Express exists. Decide whether the generated file, not the walk, becomes the oracle. |
| instanceTarget.test.js | UNSURE | `tests/helpers/instance.js` (`resolveTarget`, the `GP_TEST_BINARY` switch) | Tests the test harness itself. Keep it if the harness is kept, which the Rust parity run needs. |
| valheimLaunch.test.js | UNSURE | `ui/src/configParsers/valheimLaunch.js` | A UI parser. Keep it only if the Rust server or UI must parse the Valheim launch line in the same way. |

## Surprises and gaps

- Six HTTP-ready API tests import pure helpers from src (`tarZip`, `updateSignature`, `presetService`, `modService`, `backupService.propertyValue`). These need a fixture or a Rust equivalent before they can target a binary: `backups`, `backupMinecraft`, `manage`, `mods`, `selfUpdate`, `signedUpdates`.
- `selfUpdate` and `signedUpdates` use `ipc: true`. `startInstance` refuses that with `GP_TEST_BINARY`, so these two cannot run against another binary yet.
- 28 unit game tests scan the whole `games/` folder from disk (readdirSync). The Rust port needs the game definitions as data, or a fixed list of games, for these to pass.
- 12 game tests exercise the Windows launch path (`batchLaunch`, `cmdSafe`, `windowlessLauncher`), so the Rust port must reproduce cmd and .bat quoting if it keeps those launch paths.
- `game-l4d2`, `game-squad` and `game-terraria` call the real mod or addon download functions. The files have no local stand-in server, so they either reach the network or depend on a stub I did not verify.
- `contractRoutes` (UNSURE) is the only unit test tied to the route contract in `docs/contract/routes.md`.
- Seven unit tests and five API tests are `windowsOnly` (they skip on Linux). Two API tests call Windows system tools directly: `backupExclusions` runs `tar.exe`, and `secretsLocation` runs `attrib.exe` and `icacls.exe`.
- Real OS resources: process spawns (`processCheck`, `serverBundle`, `foreignProcess`, and every API test that starts a stand-in game), real TCP/UDP sockets (`portProbe`, the RCON and telnet tests, `communityView`, `ports`, `rconRotation`), `icacls.exe` (`lockDownDataDir`, `readJson`, `secretsLocation`), and the `tar` binary (`archiveFormats`).

## S0 conversion result

23 of the 39 IN-PROCESS tests were converted to `startInstance()` (real HTTP, can target `GP_TEST_BINARY`); `Api` gained `fetch()`, `cookieFor(creds, headers)` and Host-header calls (via `node:http`). The other 16 stay IN-PROCESS on purpose: they import Node service/store modules and seed or inspect them directly, mock outbound HTTP in-process (`MockAgent`), or hand `panel.app` to a custom server. Each needs a purpose-built seam in the Rust daemon (a test-only endpoint or fixture) before it can move, so they are tracked for S3+ and are not part of the parity oracle yet: auditTrail, communityListenerLimits, communityPack, consoleScope, destinationAlerts, discordAddress, files, minecraftOps, panelUpdateTrust, roleRoutes, roles, scopedAccess, sessions, uploadsAndLimits, webInstall, zipInstall.
