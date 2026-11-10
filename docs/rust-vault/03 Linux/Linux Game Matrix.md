---
tags: [linux, matrix]
status: cross-checked-with-linuxgsm (no install verified)
---
# Linux Game Matrix

One row per game (89). Columns: slug · Steam app id · Linux dedicated server on Steam? (yes/no/unknown) · tier (native/wine/unsupported) · evidence (link to `docs/research/games/<slug>/00-overview.md` or source URL) · verified on (date, distro) · notes.

Rules: never guess — write `NOT FOUND` when the research vault and web don't say. A tier of `native` or `wine` only counts after a verified install+start (see [[ADR-006 Linux game execution]]).

Populated by the wave-2 research pass (88 rows, 2026-11-09). **Every `native`/`wine` tier here is provisional**: it reflects what a source claims, not a verified install+start, and several rest on weak evidence (a def-file header, a LinuxGSM remark). `NOT FOUND` rows (about 25) need web research. Pavlov VR, Quake Live and RuneScape Dragonwilds have vault overviews but no game def, so they are not listed. Final verification belongs to [[S10 Linux maturity]].

| slug | app id | linux server | tier | evidence | verified | notes |
|---|---|---|---|---|---|---|
| abiotic | 2857200 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\abiotic.js:1-7, 94-95 | | No 00-overview.md in vault. Def names only Windows .exe files. |
| armareforger | 1874900 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\armareforger.js:7, 12, 29 | | No 00-overview.md in vault. Only a code comment mentions a "Linux example" (line 12); no Linux server stated. Program named ArmaReforgerServer.exe. |
| barotrauma | 1026340 | yes | native | C:\GodlyPanel\src\server\data\games\barotrauma.js:2 | | No 00-overview.md in vault. Def header says "Windows and Linux." Linux binary name NOT FOUND (def uses DedicatedServer.exe). |
| dst | 343050 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\dst.js:20 | | No 00-overview.md in vault. Def names only a Windows exe. |
| icarus | 2089300 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\icarus.js:14-19 | | No 00-overview.md in vault. Def names only Windows exes. |
| necesse | 1169370 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\necesse.js:6, 30 | | No 00-overview.md in vault. Java server with a bundled Windows jre (jre\bin\java.exe); Linux not stated. |
| scum | 3792580 | no | unsupported | C:\GodlyPanel\src\server\data\games\scum.js:1 | | No 00-overview.md in vault. Def header says "Windows only." |
| soulmask | 3017310 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\soulmask.js:13-21 | | No 00-overview.md in vault. Def names only Windows exes. |
| squad | 403240 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\squad.js:7, 39 | | No 00-overview.md in vault. Def names only a Windows exe. |
| starrupture | 3809400 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\starrupture.js:3-4 | | No 00-overview.md in vault. Def names only Windows exes. |
| unturned | 1110390 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\unturned.js:6, 24 | | No 00-overview.md in vault. Def names only Unturned.exe. |
| vein | 2131400 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\vein.js:9-10, 27 | | No 00-overview.md in vault. Def names only Windows exes. |
| spaceengineers | 298740 | no | unsupported | C:\GodlyPanel\src\server\data\games\spaceengineers.js:1 | | No 00-overview.md in vault. Def header says "Windows only." |
| terraria | none in def (no Steam server app id) | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\terraria.js:10, 15, 268 | | No 00-overview.md in vault (terraria-vanilla has one). Def ships a start-tModLoaderServer.sh, but no source states a Linux server. |
| garrysmod | 4020 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\garrysmod.js:6-7, 23 | | No 00-overview.md in vault. Def names srcds.exe; LinuxGSM is cited for the command line only. |
| l4d2 | 222860 | NOT FOUND | unknown | C:\GodlyPanel\src\server\data\games\l4d2.js:4-7, 34 | | No 00-overview.md in vault. Def names srcds.exe; LinuxGSM is cited for other facts only. |
| minecraft-vanilla | none (non-Steam; Mojang server.jar) | yes | native | C:\GodlyPanel\docs\research\games\APP-ID-DISCREPANCIES.md:47; C:\GodlyPanel\docs\research\games\minecraft-vanilla\00-overview.md:9 | | Vault audit says the same server.jar runs on Windows and Linux (medium confidence). Overview platform field is unknown. Java program, not a Steam app. |
| acc | 1430110 (game id unknown) | no | wine | C:\GodlyPanel\docs\research\games\acc\00-overview.md:9, 40 | | Platform field is windows. Linux only through Wine or Docker, per community sources; no native Linux server stated. |
| ageofchivalry | 17515 (game 17510) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\ageofchivalry\00-overview.md:9, 21 | | Platform field is windows; no Linux statement found. Half-Life 2 total conversion run with srcds.exe. |
| arma3 | 233780 (game 107410) | yes | native | C:\GodlyPanel\docs\research\games\arma3\00-overview.md:9, 12, 21, 37 | | Free SteamCMD server package for Windows and Linux; Linux binary arma3server_x64. Anonymous login disputed. |
| assettocorsa | 302550 (game 244210) | yes | native | C:\GodlyPanel\docs\research\games\assettocorsa\00-overview.md:9, 12, 37, 62 | | acServer named for Linux on the pages. Overview says a Linux run of a Windows-targeted depot is not confirmed on a real install. |
| astroneer | 728470 (game id unknown) | no | wine | C:\GodlyPanel\docs\research\games\astroneer\00-overview.md:9, 21, 38 | | Windows build run under Proton on Linux; no native Linux server. Line 41 mentions a Linux server forcing encryption off, which is unclear. |
| atlas | 1006030 (game 834910 seen only as a Workshop folder) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\atlas\00-overview.md:9, 55 | | Overview says platform support is UNSURE; all pages show Windows paths and batch files. |
| ats | 2239530 (game 270880) | yes | native | C:\GodlyPanel\docs\research\games\ats\00-overview.md:9 | | Frontmatter platform only. The overview names no Linux binary or start line, so the Linux exe is NOT FOUND. |
| avorion | 565060 (game 445220) | yes | native | C:\GodlyPanel\docs\research\games\avorion\00-overview.md:9, 38, 59 | | Linux start line ./bin/AvorionServer per the launch-args page. Which process stays running is NOT FOUND. |
| ballisticoverkill | 416880 (game 296300) | yes | native | C:\GodlyPanel\docs\research\games\ballisticoverkill\00-overview.md:12, 29, 36, 41 | | Linux binary ./BODS.x86_64 from LinuxGSM defaults. Windows build NOT FOUND; platform field unknown; anonymous login NOT FOUND. |
| bannerlord | 1863440 (game id unknown) | yes | native | C:\GodlyPanel\docs\research\games\bannerlord\00-overview.md:9, 12 | | Linux path bin/Linux_Shipping_Server/DedicatedCustomServer.Starter. App id is community-only per the audit. |
| battalionlegacy | 805140 (game 489940) | yes | native | C:\GodlyPanel\docs\research\games\battalionlegacy\00-overview.md:9, 12, 29, 47 | | BattalionServer.sh on Linux; Linux binary name conflicts with BattalionServer-Linux-Shipping. |
| blackmesa | 346680 (game 362890) | yes | native | C:\GodlyPanel\docs\research\games\blackmesa\00-overview.md:9, 12, 29, 37 | | srcds_run on Linux. Windows exe NOT FOUND. |
| bladesymphony | 228780 (game id unknown; GSLT id 225600 conflict) | yes | native | C:\GodlyPanel\docs\research\games\bladesymphony\00-overview.md:9, 29, 36, 44 | | Official Linux steps use srcds_run.sh. Anonymous login conflicts (Valve list says no). Graceful in-game stop NOT FOUND. |
| brainbread2 | 475370 (game 346330) | yes | native | C:\GodlyPanel\docs\research\games\brainbread2\00-overview.md:9, 12, 29, 54 | | Frontmatter windows-and-linux. Linux server executable name NOT FOUND. |
| chivalry | 220070 (game 219640) | yes | native | C:\GodlyPanel\docs\research\games\chivalry\00-overview.md:9, 32, 36 | | Frontmatter windows-and-linux; LinuxGSM script (./cmwserver) documented for Linux. |
| colonysurvival | 748090 (game 366090) | yes | native | C:\GodlyPanel\docs\research\games\colonysurvival\00-overview.md:9, 12, 29, 37 | | colonyserver.x86_64 on Linux takes the same arguments as Windows. |
| counterstrike2 | 730 | yes | native | C:\GodlyPanel\docs\research\games\counterstrike2\00-overview.md:9, 12, 29 | | cs2.sh run from the game folder on Linux. |
| craftopia | 1670340 (game 1307550) | yes | native | C:\GodlyPanel\docs\research\games\craftopia\00-overview.md:9, 12, 37, 45 | | Craftopia.x86_64 on Linux. Beta branch conflict (public vs legacy). |
| dayofdragons | 1088320 (game 1088090) | yes | native | C:\GodlyPanel\docs\research\games\dayofdragons\00-overview.md:9, 31, 57 | | Frontmatter windows-and-linux and a LinuxServer config folder. Linux server exe name NOT FOUND. |
| dayofinfamy | 462310 (game 447820) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\dayofinfamy\00-overview.md:9 | | Platform field unknown; no Linux statement in the overview. |
| dods | 232290 (game 300) | yes | native | C:\GodlyPanel\docs\research\games\dods\00-overview.md:9, 54 | | Overview says an Ansible role README proves a Linux install exists. Linux exe NOT FOUND. Owners-only hint in the audit. |
| doubleaction | 317800 | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\doubleaction\00-overview.md:9, 61 | | Platform field unknown. Only Windows instructions were found. |
| dystopia | 17585 (game 17580; GSLT id unsure) | yes | native | C:\GodlyPanel\docs\research\games\dystopia\00-overview.md:9, 12, 44 | | bin/linux32/srcds on Linux (Dockerfile); SteamDB lists a Linux depot 806641. |
| empires | 460040 (game 17740) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\empires\00-overview.md:53 | | Overview says platform (Windows, Linux or both) NOT FOUND. |
| empyrion | 530870 (game 383120) | no | wine | C:\GodlyPanel\docs\research\games\empyrion\00-overview.md:21, 37 | | Windows-only server run through Wine on Linux (Red Switches and Pterodactyl egg, per overview). No native Linux build. |
| ets2 | 1948160 (game 227300) | yes | native | C:\GodlyPanel\docs\research\games\ets2\00-overview.md:9, 29 | | Linux launcher server_launch.sh per overview. Server exe name NOT FOUND. |
| fof | 295230 (game 265630) | yes | native | C:\GodlyPanel\docs\research\games\fof\00-overview.md:9, 12, 37, 40 | | srcds_run on Linux; Metamod and SourceMod Linux tar.gz builds. |
| hlds | 90 (game id unknown; store app 10) | yes | native | C:\GodlyPanel\docs\research\games\hlds\00-overview.md:9, 12, 37, 45 | | hlds_run on Linux. Valve says -console is Windows only; the ReHLDS egg uses it on Linux. |
| hurtworld | 405100 (game 393420) | yes | native | C:\GodlyPanel\docs\research\games\hurtworld\00-overview.md:9, 32, 43 | | LinuxGSM hwserver stop command. Anonymous login conflict (wiki says yes, LinuxGSM says a Steam login is needed). |
| hyperchargeunboxed | 1045940 (game 523660) | yes | native | C:\GodlyPanel\docs\research\games\hyperchargeunboxed\00-overview.md:9, 12, 29 | | UnboxedServer.sh from a 2020 community guide. Store API does not confirm 1045940 (audit, medium confidence). |
| insurgency | 237410 (game 222880) | yes | native | C:\GodlyPanel\docs\research\games\insurgency\00-overview.md:9, 12, 44 | | srcds_linux per the Valve page. The general srcds_run page is not Insurgency-specific. |
| insurgencysandstorm | 581330 | yes | native | C:\GodlyPanel\docs\research\games\insurgencysandstorm\00-overview.md:9, 29, 44, 53 | | InsurgencyServer-Linux-Shipping. Conflict: LinuxGSM says only a 32-bit binary exists. |
| iosoccer | 673990 (game 673560) | yes | native | C:\GodlyPanel\docs\research\games\iosoccer\00-overview.md:9, 12, 29 | | srcds_run on Linux per LinuxGSM and SteamAH. Steam store page for 673990 unreadable. |
| killingfloor | 215350 (Linux server 215360; game 1250) | yes | native | C:\GodlyPanel\docs\research\games\killingfloor\00-overview.md:27, 44, 46 | | Sources disagree on app id. GameHostBros and LinuxGSM describe a Linux server; neither is official. Not verified. |
| killingfloor2 | 232130 (game 232090, unsure) | yes | native | C:\GodlyPanel\docs\research\games\killingfloor2\00-overview.md:9, 12, 29 | | KFGameSteamServer.bin.x86_64 on Linux. Windows binary NOT FOUND. |
| medievalengineers | 367970 (game 333950) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\medievalengineers\00-overview.md:9 | | Frontmatter platform says windows; no Linux statement. Id rests on the SteamCMD script and a forum post. |
| militaryconflictvietnam | 1136190 (game 1012110) | yes | native | C:\GodlyPanel\docs\research\games\militaryconflictvietnam\00-overview.md:9, 12, 36, 45 | | Overview says the Valve wiki and SteamDB list Windows and Linux. Install command and login type not confirmed. |
| miscreated | 302200 (game 299740) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\miscreated\00-overview.md:9; C:\GodlyPanel\src\server\data\games\miscreated.js:3 | | Platform field windows; no Linux statement. Program is MiscreatedServer.exe. |
| mordhau | 629800 | yes | native | C:\GodlyPanel\docs\research\games\mordhau\00-overview.md:12, 29, 37, 43 | | MordhauServer-Linux-Shipping on Linux. Conflict with MordhauServer.sh as the Linux name. |
| motortown | 2223650 (game 1369670; unverified) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\motortown\00-overview.md:9, 44, 53 | | Platform unsure. A vendor says Windows-only and Wine/Proton unsupported; a Steam discussion comment says it works under Proton or Wine. Unresolved. |
| nmrih | 317670 (game 224260) | yes | native | C:\GodlyPanel\docs\research\games\nmrih\00-overview.md:9, 12, 29 | | srcds_run on Linux; srcds.exe for Windows (generic SRCDS). |
| ns2 | 4940 (game 4920 conflict) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\ns2\00-overview.md:27, 52 | | A LinuxGSM wrapper exists, but the overview says Linux binaries are not confirmed on fetched pages. |
| nucleardawn | 111710 (game 17710) | yes | native | C:\GodlyPanel\docs\research\games\nucleardawn\00-overview.md:9, 12, 29 | | LinuxGSM says the server binary is 32-bit only. Linux binary name NOT FOUND. |
| ohd | 950900 (game 736590) | yes | native | C:\GodlyPanel\docs\research\games\ohd\00-overview.md:12, 29, 37 | | HarshDoorstopServer-Linux-Shipping under HarshDoorstop/Binaries/Linux. Frontmatter platform unknown; Windows exe NOT FOUND. |
| pixark | 824360 (game 593600; conflict) | no | wine | C:\GodlyPanel\docs\research\games\pixark\00-overview.md:29, 41 | | PixARKServer.exe runs under Wine on Linux hosts (Nodecraft guide). No native Linux server stated. |
| pvkii | 17575 (game 17570) | yes | native | C:\GodlyPanel\docs\research\games\pvkii\00-overview.md:9, 12, 29 | | LinuxGSM default ./srcds_run. Windows exe NOT FOUND. |
| redorchestra | 223240 (Windows); Linux server app 223250 | yes | native | C:\GodlyPanel\docs\research\games\redorchestra\00-overview.md:7, 9, 21 | | Linux build is 32-bit only, per LinuxGSM. Anonymous login unsure. |
| risingstorm2 | 418480 (game 418460) | no | unsupported | C:\GodlyPanel\docs\research\games\risingstorm2\00-overview.md:53 | | Only community sources say "only supports Windows server"; official Linux support NOT FOUND. |
| risingworld | 339010 (game 324080) | yes | native | C:\GodlyPanel\docs\research\games\risingworld\00-overview.md:9, 12, 37 | | linux_startscript.sh and linux64 library path; runs as java -jar server.jar. |
| scpsl | 996560 (game 700330) | yes | native | C:\GodlyPanel\docs\research\games\scpsl\00-overview.md:9, 29, 37 | | ./LocalAdmin on Linux. Linux binary name NOT FOUND. |
| stationeers | 600760 | yes | native | C:\GodlyPanel\docs\research\games\stationeers\00-overview.md:9, 12, 29, 36 | | rocketstation_DedicatedServer.x86_64 is the Linux example. Needs xvfb on Linux. |
| stormworks | 1247090 (game 573090; conflict) | no | wine | C:\GodlyPanel\docs\research\games\stormworks\00-overview.md:12, 21, 29, 37 | | Windows server run through Wine on Linux (Pterodactyl egg, server64.exe). No native Linux server stated. |
| survivethenights | 1502300 | yes | native | C:\GodlyPanel\docs\research\games\survivethenights\00-overview.md:32, 46 | | Inferred from a LinuxGSM statement that the server binary is 32-bit Linux. No official page names a Linux server. |
| teamfortress2 | 232250 (game unknown; token uses 440) | yes | native | C:\GodlyPanel\docs\research\games\teamfortress2\00-overview.md:9, 12, 36, 37 | | srcds_run -console on Linux; Linux needs 32-bit libraries. |
| terraria-vanilla | none (distributed outside Steam; store id 105600 is the client) | yes | native | C:\GodlyPanel\docs\research\games\terraria-vanilla\00-overview.md:9, 29, 37 | | TerrariaServer.bin.x86_64 for Linux 64-bit, from the terraria.org zip. |
| tf2classified | 3557020 (game 3545060) | yes | native | C:\GodlyPanel\docs\research\games\tf2classified\00-overview.md:9, 12, 29 | | srcds.sh on Linux, launched with -steam. |
| theforest | 556450 (game 242760) | no | wine | C:\GodlyPanel\docs\research\games\theforest\00-overview.md:9, 21, 37 | | Windows-only binary; no native Linux build. Hosts run it under Wine with xvfb-run. |
| thefront | 2612550 (Linux 2334200; game 2285150) | unknown | unknown | C:\GodlyPanel\docs\research\games\thefront\00-overview.md:9, 44, 46 | | Sources conflict: LinuxGSM describes a Linux install; LOW.MS says there is no Linux build. Unresolved. |
| theisle | 412680 (game 376210) | yes | native | C:\GodlyPanel\docs\research\games\theisle\00-overview.md:9, 29, 37 | | ./TheIsleServer.sh on Linux. The Linux launch line comes from one source only. |
| towerunite | 439660 (game 394690) | yes | native | C:\GodlyPanel\docs\research\games\towerunite\00-overview.md:9, 12, 36, 37 | | TowerServer-Linux-Shipping; official Linux guide. Needs steamclient.so copied. Anonymous login conflict. |
| warfork | 1136510 (game 671610) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\warfork\00-overview.md:27, 36, 39 | | Only a LinuxGSM ./wfserver stop command is stated. No Linux server binary named. |
| wreckfest | 361580 (game 228380) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\wreckfest\00-overview.md:9, 29, 55 | | Platform field windows. Only a Wine 1.8-era bug report exists; it is not a support statement. |
| wurmunlimited | 402370 (game 366220) | yes | native | C:\GodlyPanel\docs\research\games\wurmunlimited\00-overview.md:9, 29, 37 | | ./WurmServerLauncher on Linux. Headless Linux also needs GTK SWT and Xvfb. |
| zps | 17505 (game 17500) | yes | native | C:\GodlyPanel\docs\research\games\zps\00-overview.md:9, 12, 37 | | srcds_run Linux launcher. Community guide says Steam Runtime and gdb are needed. |
| eco | 739590 (game 382310) | yes | native | C:\GodlyPanel\docs\research\games\eco\00-overview.md:9, 29, 43 | | EcoServer on Linux. Wiki Linux page is stale (Beta 9.4.1). |
| starbound | 533830 (game 211820) | yes | native | C:\GodlyPanel\docs\research\games\starbound\00-overview.md:9, 12, 29, 37 | | starbound_server runs from the linux/ folder. |
| humanitz | 2728330 (game 1766060) | yes | native | C:\GodlyPanel\docs\research\games\humanitz\00-overview.md:9, 12, 29, 36 | | HumanitZServer.sh on Linux. Linux beta needs -beta linuxbranch. |
| l4d | 222840 (game 500) | NOT FOUND | unknown | C:\GodlyPanel\docs\research\games\l4d\00-overview.md:9, 29 | | Frontmatter says windows-and-linux, but the overview says no Left 4 Dead page confirms it. Generic Source pages name srcds_run. |
| css | 232330 (game 240) | yes | native | C:\GodlyPanel\docs\research\games\css\00-overview.md:9, 12, 29, 42 | | srcds_run on Linux. Valve's libstdc++.so.6 rename workaround is described but not verified; do not run it blind. |
| hl2dm | 232370 (game 320) | yes | native | C:\GodlyPanel\docs\research\games\hl2dm\00-overview.md:9, 21, 29, 38 | | srcds_run on Linux. Sources conflict on max players; the stop method comes from a hosting guide only. |
| svencoop | 276060 (game 225840) | yes | native | C:\GodlyPanel\docs\research\games\svencoop\00-overview.md:9, 12, 29, 38 | | svends_run on Linux. Name conflict: SvenDS.exe vs svends.exe on Windows. |

## LinuxGSM cross-check (2026-11-09)
Source: LinuxGSM `lgsm/data/serverlist.csv` (148 games, fetched 2026-11-09). A game listed there has a maintained Linux server path, which is stronger evidence than a def-file header, but it is still **not** a verified install+start, so no tier moves to "verified". 67 of the 88 game defs map to a LinuxGSM entry.

**Upgrade `unknown` to "Linux server exists (LinuxGSM)", tier native (provisional):**
armareforger, dst, necesse, soulmask, squad, unturned, terraria, garrysmod, l4d2, l4d, dayofinfamy, doubleaction, empires, ns2, warfork, thefront.
Check `thefront` first: its matrix row said unknown, and the LinuxGSM `tf` mapping is from memory of the short name.

**Matrix says native but LinuxGSM has no entry (needs another source):** bannerlord, battalionlegacy.

**Not in LinuxGSM, consistent with the matrix (wine, unsupported or unknown):** acc, astroneer, empyrion, pixark, stormworks, theforest (wine); scum, spaceengineers, risingstorm2 (unsupported); abiotic, icarus, starrupture, vein, ageofchivalry, atlas, medievalengineers, miscreated, motortown, wreckfest (unknown, likely Windows-only, so wine tier or unsupported).

**Remaining work, which needs a Linux machine (S10):** actually install and start each game with SteamCMD on Ubuntu 24.04 / Debian 12 (D-05), record the executable name and `ldd` result, and move the tier to verified.
