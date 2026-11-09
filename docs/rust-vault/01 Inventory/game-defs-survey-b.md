# Game definitions survey (part B)

Scope: C:\GodlyPanel\src\server\data\games\*.js, files after killingfloor.js in sorted order (killingfloor2.js through zps.js, 44 files). index.js skipped.

Classification: DATA = literal objects/arrays/strings only. TEMPLATE = string templates with simple interpolation. LOGIC = functions with branches, loops, regex, file or network access, config parsing, or computed values.

| slug | LOC | classification | logic found | launch emitted | linux-relevant notes |
|---|---|---|---|---|---|
| killingfloor2 | 108 | LOGIC | batSafe regex strip; mapOf NAME_WORD regex; portOf range clamp | `start /MIN "<name>" /D "%~dp0Binaries\Win64" KFServer.exe "kf-bioticslab?Port=7811?QueryPort=7813"` | KFServer.exe name conflicting in header (says both checked and UNVERIFIED); needs VC++2012 vcredist; backslash paths; cmd start |
| l4d | 188 | LOGIC | cfgText throws on quote/semicolon/backslash; cleanLoginToken regex; batSafe regex; wholeNumber clamp; NAME_WORD check | `start /MIN "<name>" srcds.exe -console -game left4dead -port <n> +maxplayers <n> +map <map> +exec server.cfg` | srcds.exe; cmd start; backslash cfg path (left4dead\cfg\server.cfg); Windows .bat |
| l4d2 | 340 | LOGIC | downloadAddons runs SteamCMD and copies files; parseAddonIds regex; isPackage reads VPK magic bytes; filesUnder walks dirs; cfgText; cleanLoginToken | `start /MIN "<name>" srcds.exe -console -game left4dead2 -port <n> -strictportbind +maxplayers <n> +map <map> +exec server.cfg -condebug` | srcds.exe; SteamCMD execFile of steamcmd.exe; backslash paths in cfg and addons; os.tmpdir; Windows .bat |
| medievalengineers | 112 | LOGIC | windowTitle regex strip; nameText throws on control chars; xmlText escaping; server XML built in code | `cd /d "%~dp0DedicatedServer64"` then `start /MIN "<title>" MedievalEngineersDedicated.exe -console -path "%~dp0Data"` | .exe; cmd cd /d and start; backslash paths; Windows-only per the description |
| militaryconflictvietnam | 150 | LOGIC | cfgText throws on quote/semicolon/backslash; batSafe regex; wholeNumber clamp; NAME_WORD map check throws | `start /MIN "<name>" srcds_x64.exe -console -game vietnam -port 25970 +maxplayers <n> +map mcv_bridge +exec server.cfg` | srcds_x64.exe; cmd start; backslash cfg path (vietnam\cfg\server.cfg) |
| minecraft-vanilla | 168 | LOGIC | motdText throws on backslash and control chars; memoryGB range and whole-number parse; port range check; eula conditional; resolveParams validation; webInstall Mojang resolver (network) | `start /MIN "<name>" java -Xmx<n>G -jar "%~dp0server.jar" --nogui` | java must be on Windows PATH; processName java.exe; cmd start; backslash installDir in config paths; Mojang download is platform-neutral |
| miscreated | 104 | LOGIC | batSafe regex strip; portOf range check throws | `start /MIN "<name>" Bin64_dedicated\MiscreatedServer.exe -mis_gameserverid 1337 -sv_port <port> +sv_servername "<name>"` | MiscreatedServer.exe; backslash program path; processName MiscreatedServer.exe; cmd start |
| mordhau | 164 | LOGIC | textFor throws on control chars and over-length; batSafe regex; nameOf fallback chain; postWrite adds conditional warnings | `start /MIN "<name>" MordhauServer.exe /Game/Mordhau/Maps/Grad/FL_Grad -MaxSlots=48 -Port=25900 -queryport=25902 -beaconport=25903` | MordhauServer.exe and Shipping exe (processName); backslash Game.ini path; cmd start; minimized window for manual ^C |
| motortown | 122 | LOGIC | portOf throws on out-of-range; portsOf cross-checks query port >= game+2 and throws; batSafe regex strip | `start /MIN "<name>" MotorTown\Binaries\Win64\MotorTownServer-Win64-Shipping.exe Jeju_World?listen? -server -log -useperfthreads -Port=9600 -QueryPort=9602` | .exe in backslash relative path; cmd start; processName .exe; install needs owning Steam account (anonymous fails per guide) |
| necesse | 174 | LOGIC | UNSAFE regex filter (incl. non-ASCII); worldName regex and clamp; windowTitle regex; playerLimit clamp; launchPassword throws; postWrite warnings | `start /MIN "<title>" "jre\bin\java.exe" -jar Server.jar -nogui -localdir -mod .\mods -world "<name>" -port 14159 -slots <n>` | jre\bin\java.exe backslash path; cmd start; processName java.exe; mods\ backslash path; non-ASCII stripped for cmd code page |
| nmrih | 174 | LOGIC | batSafe regex strip; wholeNumber clamp; cfgText throws on quote/semicolon/backslash; cleanLoginToken regex; NAME_WORD map check throws | `start /MIN "<name>" srcds.exe -console -game nmrih -port 25985 +maxplayers <n> +map nmo_broadway +exec server.cfg` | srcds.exe; cmd start; backslash cfg path (nmrih\cfg\server.cfg); srcds_run (Linux) noted in header but not used |
| ns2 | 109 | LOGIC | nameText throws on control chars; batSafe regex strip; config paths built from installDir | `start /MIN "<name>" x64\Server.exe -name "<name>" -map ns2_summit -limit 20 -port 27040 -config_path "%~dp0config" -logdir "%~dp0serverlogs"` | x64\Server.exe backslash path; cmd start; processName Server.exe; Workshop mods via -mods; AppData default paths redirected |
| nucleardawn | 159 | LOGIC | cfgText throws on quote/semicolon/backslash; NAME_WORD map check throws; wholeNumber/playerLimit clamp; batSafe regex | `start /MIN "<name>" ndsrv.exe -console -game nucleardawn -port 25961 +maxplayers <n> +map downtown +exec server.cfg` | ndsrv.exe; cmd start; backslash cfg path (nucleardawn\cfg\server.cfg); server.cfg folder UNVERIFIED |
| ohd | 126 | LOGIC | mapName regex throws on bad chars; portOf range clamp; nameText/batSafe regex strip | `start /MIN "<name>" HarshDoorstop\Binaries\Win64\HarshDoorstopServer-Win64-Shipping.exe HarshDoorstop Jaziira_AASSmall?MaxPlayers=32 -SteamServerName="<name>" -Port=27050 -QueryPort=27052` | Windows exe name inferred from Linux name (header both says checked and UNVERIFIED); backslash paths; cmd start; no stop command |
| pixark | 145 | LOGIC | sessionText regex strip and slice; passwordText regex throws; playerLimit clamp; resolveParams line-break check; URL built with conditional password args | `start /MIN "<title>" "ShooterGame\Binaries\Win64\PixARKServer.exe" "CubeWorld_Light?listen?MaxPlayers=..?SessionName=..?Port=27730?QueryPort=27740?RCONPort=27750..." -NoBattlEye -CubePort=27760 -game -server -log` | .exe in backslash path (Wine not set up); cmd start; processName PixARKServer.exe; Windows-only per the description |
| pvkii | 155 | LOGIC | cfgText throws on quote/semicolon/backslash; NAME_WORD map check throws; wholeNumber clamp; batSafe regex | `start /MIN "<name>" srcds_win64.exe -console -game pvkii -strictportbind -port 25922 +maxplayers <n> +map bt_island +exec server.cfg` | srcds_win64.exe (srcds.exe is a launcher per header); backslash cfg path; cmd start; processName srcds_win64.exe |
| redorchestra | 161 | LOGIC | setIniValue parses and edits ini lines with loops and branches; iniText throws; mapName regex and .rom fix; portOf clamp; batSafe regex | `start /MIN "<name>" system\ucc.exe server RO-Konigsplatz.rom?game=ROEngine.ROTeamGame -log=ServerLog.log` | system\ucc.exe backslash path; cmd start; RedOrchestra.ini written under system\; Windows Tripwire tool; port and Stop unverified |
| risingstorm2 | 151 | LOGIC | iniText throws on semicolon/control; mapName regex throws; portOf clamp; buildConfigFile conditional AccessControl section; batSafe regex | `start /MIN "<name>" Binaries\Win64\VNGame.exe VNSU-SongBe?MaxPlayers=32 -Port=27070 -QueryPort=27072 -log` | VNGame.exe; backslash paths (ROGame\Config\ROGame.ini); cmd start; needs VC++2012 x64 (MSVCP110.dll) |
| risingworld | 114 | LOGIC | propText throws on backslash or control chars; batSafe regex strip | `start /MIN "<name>" RisingWorldServer.exe -batchmode -nographics` | RisingWorldServer.exe; cmd start; backslash configPaths; Unity Windows server |
| scpsl | 77 | LOGIC | windowTitle regex strip; port fallback via Number(...) \|\| default | `start /MIN "<title>" LocalAdmin.exe 25977 --acceptEULA --useDefault` | LocalAdmin.exe and SCPSL.exe; cmd start; settings under %APPDATA% (outside install); processName LocalAdmin.exe |
| scum | 124 | LOGIC | batSafe regex; iniValue regex strip; playerLimit clamp with Math.min; conditional config build | `set __COMPAT_LAYER=RunAsInvoker` then `start /MIN "<name>" SCUM\Binaries\Win64\SCUMServer.exe -log -port=<p> -QueryPort=<q> -MaxPlayers=<n>` | SCUMServer.exe; __COMPAT_LAYER is Windows-only; backslash paths; cmd start; checked admin manifest needs RunAsInvoker |
| soulmask | 148 | LOGIC | quoted() regex and %/backslash escaping; random admin password when empty (crypto); modIdsOf regex; wholeNumber clamp; levelOf lookup; parseWorkshopIds from dst.js | `set SteamAppId=2646460` then `start /MIN "<title>" "WS\Binaries\Win64\WSServer-Win64-Shipping.exe" Level01_Main -log -server -PORT=8777 -QueryPort=8779 -adminpsw=... -pve -mod=...` | WSServer .exe; backslash path; cmd set and start; copies steamclient64.dll and other Windows DLLs; telnet save command |
| spaceengineers | 152 | LOGIC | serverName regex strip; worldFolderName regex and Windows reserved-name check; xmlText escaping; playerLimit clamp; cfg XML built in code | `cd /d "%~dp0DedicatedServer64"` then `start /MIN "<title>" SpaceEngineersDedicated.exe -console -path "%~dp0Data" -port 27116` | .exe; cmd cd and start; backslash premade path (..\Content\CustomWorlds); Windows reserved folder names; Windows-only per header |
| squad | 319 | LOGIC | setLine regex edits Server.cfg; parseModIds regex loop with throws; serverNameText throws; downloadMods runs SteamCMD and renames or copies folders; wholeNumber clamp | `start /MIN "<name>" SquadGame\Binaries\Win64\SquadGameServer.exe Port=7787 QueryPort=27165 beaconport=15000 FIXEDMAXPLAYERS=80 RANDOM=NONE -log` | SquadGameServer.exe; SteamCMD execFile; backslash paths in ServerConfig and Plugins\Mods; cmd start; Steam must be closed; VC++ runtimes |
| starbound | 141 | LOGIC | portOf and wholeNumber clamp; batSafe regex; nameText throws on control chars; JSON config built in code | `start /MIN "<name>" win64\starbound_server.exe` (no args) | win64\starbound_server.exe backslash path; config at storage\starbound_server.config; cmd start; Windows exe in win64 folder |
| starrupture | 106 | LOGIC | worldName regex strips forbidden chars and slices to 20; windowTitle regex strip; DSSettings JSON built from computed name | `start /MIN "<title>" StarRuptureServerEOS.exe -Log -Port=7780 -RCWebControlDisable -RCWebInterfaceDisable` | StarRuptureServerEOS.exe launcher and Shipping exe (processName); backslash paths; cmd start; Windows-only Steam app |
| stationeers | 134 | LOGIC | passwordOf regex refuses spaces and cmd chars; worldOf case-insensitive lookup that throws; portOf range check; safeText regex; conditional password on settings line | `start /MIN "<name>" rocketstation_DedicatedServer.exe -batchmode -nographics -logfile "%~dp0server.log" -LOAD Panel Mars2 -settings ServerName "<name>" ... GamePort 27816 UpdatePort 27818` | rocketstation_DedicatedServer.exe; cmd start; %~dp0 path; Windows-only program; save path saves\Panel is backslash |
| stormworks | 109 | LOGIC | batSafe regex; serverDirOf regex refuses cmd chars and strips trailing backslash; postWrite computes port warning with fallback | `start /MIN "<name>" server.exe +server_dir "<installDir>"` | server.exe; backslash installDir passed as +server_dir; %appdata% path in note; cmd start; port read from server_config.xml |
| survivethenights | 103 | LOGIC | batSafe regex; cfgSafe regex strips quotes and rewrites //; portOf range check throws; buildStartScript calls portOf for validation | `start /MIN "<name>" STN_Dedicated_Server.exe` (no args) | STN_Dedicated_Server.exe; cmd start; backslash config path Config\ServerConfig.txt; Unity Windows build |
| svencoop | 178 | LOGIC | cfgText throws on quote/semicolon/backslash or //; wholeNumber clamp; NAME_WORD map check throws; batSafe regex; server.cfg built in code | `start /MIN "<name>" SvenDS.exe -console -port 27355 +maxplayers <n> +servercfgfile server.cfg +map stadium4 +log on` | SvenDS.exe vs svends.exe spelling unresolved in header; backslash cfg path (svencoop\server.cfg); cmd start; Windows install folder C:\SvenDS |
| teamfortress2 | 180 | LOGIC | cfgText throws; cleanLoginToken regex; NAME_WORD map check throws; wholeNumber clamp; token arg added conditionally; batSafe regex | `start /MIN "<name>" srcds.exe -console -game tf -port 27615 -strictportbind +maxplayers <n> +map ctf_2fort +exec server.cfg -condebug` | srcds.exe; backslash cfg path (tf\cfg\server.cfg); cmd start; console.log under tf\; Windows-only per dossier |
| terraria-vanilla | 215 | LOGIC | configText throws on control chars; worldNameOf regex with throw; portOf and playerLimit clamps; webInstall resolver fetches zip and XNA MSI with pinned SHA-256; conditional password line | `start /MIN "<name>" TerrariaServer.exe -config serverconfig.txt -port 7790 -maxplayers 16` run from `1458\Windows` | TerrariaServer.exe; zip platform folder 1458\Windows; Microsoft XNA 4.0 DLLs fetched for Windows; cmd start; backslash paths; Windows-only |
| tf2classified | 140 | LOGIC | cfgText throws on quote/semicolon/backslash or //; batSafe regex; conditional password line; server.cfg built in code | `start /MIN "<name>" srcds_win64.exe -steam -game tf2classified -console -port 25930 +exec server.cfg` | srcds_win64.exe (Windows; header also lists srcds.sh for Linux); backslash cfg path; cmd start; launch line unconfirmed by any page |
| theforest | 209 | LOGIC | cfgText throws on line break or //; argText regex refuses cmd chars and non-ASCII; playerLimit clamp; conditional admin argument; computed port fallbacks in config; conditional warnings | `start /MIN "<name>" TheForestDedicatedServer.exe -batchmode -nographics -serverPasswordAdmin "<pw>" -inittype New -nosteamclient -savefolderpath "TheForestDedicatedServer_Data" -configfilepath "...\config.cfg"` | .exe; backslash cfg path; cmd start; Windows-only per description; Ctrl+C must be sent by hand; config location unsettled between sources |
| thefront | 133 | LOGIC | batSafe and iniSafe regex strips; portOf throws; serverName fallback chain; computed beacon, query, shutdown ports (+1..+3); conditional password line | `start /MIN "<name>" ProjectWar\Binaries\Win64\TheFrontServer.exe ProjectWar ProjectWar_Start ?Listen?MaxPlayers=8 -server -game -QueueThreshold=8 -ServerName="<name>" -port=7900 ...` | TheFrontServer.exe (header also names ProjectWarServer.exe); backslash paths; TheFrontManager\ServerConfig_.ini; cmd start; Windows-only |
| theisle | 132 | LOGIC | windowTitle regex strip; iniValue regex strip; serverName and joinPassword cleaning; portNumber range clamp; conditional bServerPassword line | `start /MIN "<name>" TheIsleServer.exe ?Port=25920 -log` | TheIsleServer.exe; backslash config path; Engine.ini EOS credentials must be added by hand (server exits without them); evrima beta branch; Windows-only |
| towerunite | 134 | LOGIC | batSafe regex; iniSafe regex strip; portOf range check throws; title fallback chain; computed config file body | `start /MIN "<title>" TowerServer.exe /Game/Maps/C_Condo -log -Port=7800 -nosteamclient -QueryPort=27016` | TowerServer.exe launcher in install root (child is Shipping exe); backslash config path (Tower\Saved\Config\WindowsServer); login tokens added by hand |
| vein | 141 | LOGIC | windowTitle regex strip; iniValue regex; serverName clamps to 64 chars with fallback; slots clamp with default 16; Game.ini and Engine.ini built in code | `cd /d "%~dp0Vein\Binaries\Win64"` then `start /MIN "<title>" VeinServer-Win64-Test.exe -log -Port=8960 -QueryPort=8962` | VeinServer-Win64-Test.exe; backslash paths; cmd cd and start; processName is the Test exe; Windows-only |
| warfork | 106 | LOGIC | batSafe regex; cfgText throws on quote, semicolon, backslash; name fallback chain; computed HTTP port (port+1) | `start /MIN "<title>" wf_server_x64.exe +set sv_hostname "<name>" +set fs_usehomedir 0 +set sv_port <p> +set sv_port6 <p> +set sv_http_port <p+1>` | wf_server_x64.exe; backslash basewf\dedicated_autoexec.cfg path; cmd start; x64 Windows binary |
| wreckfest | 111 | LOGIC | batSafe regex; portOf range check throws; cmd copy line for server_config.cfg built in script string | `if not exist "server_config.cfg" ... copy /Y ... >nul` then `start /MIN "<name>" Wreckfest_x64.exe -s server_config=server_config.cfg -server_set game_port=33540 query_port=33542 steam_port=33544` | Wreckfest_x64.exe; cmd copy and if-exist syntax; backslash paths; log.txt in install folder; Windows-only |
| unturned | 226 | LOGIC | serverId regex and fallback; cleanLoginToken and parseWorkshopIds regex loops with throws; name length check throws; MAP_NAME regex; wholeNumber clamp; workshopConfig JSON; postWrite computes path length warning | `start /MIN "<title>" Unturned.exe -batchmode -nographics +InternetServer/<id>` (server ID must be last arg) | Unturned.exe; backslash Servers\<id>\Server\Commands.dat paths; cmd start; 260-char Windows path limit warned; Windows-only tool |
| wurmunlimited | 231 | LOGIC | plainText and secretWord regex/throws; worldName regex throws; worldOf fallback; windowTitle, displayName and passwordWord regex strips; wholeNumber clamps; seed-copy cmd line built from world name; conditional args | `if not exist "%~dp0Creative\wurm.ini" ... xcopy ... >nul` then `start /MIN "<title> -Wurm" WurmServerLauncher.exe start=Creative externalport=3724 queryport=27020 maxplayers=25 servername="<name>"` | WurmServerLauncher.exe; cmd xcopy and if-exist; backslash paths (dist\, world folders); Java launcher; TCP game port needs Windows Firewall |
| zps | 186 | LOGIC | batSafe regex; wholeNumber and playerLimit clamps; cfgText throws on quote, semicolon, backslash or //; NAME_WORD map check throws; cleanLoginToken regex; conditional token arg and password line | `start /MIN "<name>" srcds.exe -console -game zps -dedicated -secure -port 25952 -strictportbind -maxplayers <n> +map zpo_biotec` | srcds.exe; backslash cfg path (zps\cfg\server.cfg); cmd start; header names srcds_linux on Linux (not used); Windows-only |
| terraria | 368 | LOGIC | modNameFromTmod binary parser (7-bit lengths, offsets); parseModIds regex loop with throws; downloadMods runs SteamCMD and writes enabled.json; worldName regex; serverConfig built in code; wantsMods conditional flag | `start /MIN "<title>" "LaunchUtils\busybox64.exe" bash ./start-tModLoaderServer.sh -nosteam -config serverconfig.txt -port 7878 -players 8 -tmlsavedirectory tmldata` | busybox64.exe and dotnet.exe are Windows; backslash paths (tmldata\Mods, steamapps\workshop); Windows zip release; .bat wrapper is Windows-only; firewall prompt |

## Summary

Counts: DATA 0, TEMPLATE 0, LOGIC 44 (all 44 files in killingfloor2.js through zps.js). No file is pure data: every file has at least one helper with a regex, a throw on bad input, or a computed value. Most LOGIC is a shared Windows cmd/Source config sanitizer (batSafe, cfgText, iniText and similar), not game-specific behaviour.

Slugs with game-specific logic (beyond the shared sanitizer), for the data-expressibility question:
- l4d2: downloadAddons runs SteamCMD, walks folders, checks VPK magic bytes, copies files
- terraria: modNameFromTmod binary parser; downloadMods runs SteamCMD and writes enabled.json
- squad: downloadMods runs SteamCMD and moves Workshop folders; setLine regex edits Server.cfg
- unturned: parseWorkshopIds; serverId regex; path-length warning
- soulmask: random admin password when none given (crypto); parseWorkshopIds import
- redorchestra: setIniValue edits an ini file (section and key search)
- minecraft-vanilla: Mojang jar webInstall with resolver; EULA conditional
- terraria-vanilla: zip and Microsoft XNA MSI webInstall with pinned SHA-256
- wurmunlimited: xcopy seed line built from world name
- wreckfest: cmd copy-if-missing line built in script
- theforest: computed port fallbacks; conditional admin argument
- spaceengineers: worldFolderName with Windows reserved-name check
- starrupture: worldName regex and slice; DSSettings JSON built in code
- pixark: URL assembled from several conditional parts
- stationeers: worldOf case-insensitive lookup that throws on unknown world

Per-slug logic phrase (short):
- killingfloor2: batSafe regex; mapOf and portOf range checks
- l4d: cfgText validation; cleanLoginToken regex; batSafe regex
- l4d2: downloadAddons SteamCMD and file copy; parseAddonIds regex; VPK magic check
- medievalengineers: windowTitle regex; nameText validation; XML built in code
- militaryconflictvietnam: cfgText validation; map name check
- minecraft-vanilla: motdText validation; memory range; Mojang jar webInstall; EULA conditional
- miscreated: batSafe regex; port range check
- mordhau: textFor validation; batSafe regex; conditional warnings
- motortown: portsOf cross-check; batSafe regex
- necesse: UNSAFE regex; worldName regex; launchPassword validation
- nmrih: cfgText validation; cleanLoginToken regex; map name check
- ns2: nameText validation; batSafe regex
- nucleardawn: cfgText validation; map name check; player clamp
- ohd: mapName regex; portOf clamp
- pixark: sessionText and passwordText regex; URL assembled with conditionals
- pvkii: cfgText validation; map name check
- redorchestra: setIniValue ini editor; iniText validation; mapName .rom handling
- risingstorm2: iniText validation; mapName regex; conditional config section
- risingworld: propText validation
- scpsl: windowTitle regex; port fallback
- scum: playerLimit clamp; iniValue regex
- soulmask: quoted() escaping; random admin password; parseWorkshopIds import
- spaceengineers: worldFolderName reserved-name check; xmlText; playerLimit clamp
- squad: setLine regex edits; downloadMods SteamCMD and folder moves
- starbound: JSON config in code; nameText validation
- starrupture: worldName regex; JSON config in code
- stationeers: passwordOf and worldOf validation; conditional password
- stormworks: serverDirOf validation; port warning fallback
- survivethenights: cfgSafe regex; portOf validation
- svencoop: cfgText validation; map name check; playerLimit clamp
- teamfortress2: cfgText validation; cleanLoginToken regex; map name check
- terraria-vanilla: configText validation; worldNameOf regex; zip and XNA MSI webInstall
- terraria: modNameFromTmod binary parser; downloadMods SteamCMD and enabled.json write
- tf2classified: cfgText validation; conditional password
- theforest: argText and cfgText validation; computed port fallbacks
- thefront: batSafe and iniSafe regex; computed beacon, query, shutdown ports
- theisle: iniValue regex; portNumber clamp
- towerunite: portOf validation; iniSafe regex
- unturned: serverId regex; parseWorkshopIds; name length check; path-length warning
- vein: iniValue regex; serverName clamp; Game.ini builder
- warfork: cfgText validation; computed HTTP port
- wreckfest: portOf validation; cmd copy-if-missing line
- wurmunlimited: plainText and secretWord validation; xcopy seed line
- zps: cfgText validation; cleanLoginToken regex; map name check

Output: C:\GodlyPanel\docs\rust-vault\01 Inventory\game-defs-survey-b.md (DATA 0, TEMPLATE 0, LOGIC 44)
