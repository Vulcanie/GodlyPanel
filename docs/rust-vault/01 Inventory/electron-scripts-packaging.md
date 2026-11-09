# Electron, scripts, and packaging inventory

Read-only inventory of the Windows-heavy, non-server parts of C:\GodlyPanel. LOC is from `wc -l`. Anything not read is marked UNKNOWN.

## 1. electron/main/* and electron/preload.cjs

| File | LOC | Purpose | Electron APIs used | Windows-specific behaviour (quoted) | Headless Linux daemon + Tauri-style shell equivalent |
|---|---|---|---|---|---|
| electron/main/index.cjs | 276 | Main-process entry. Single-instance lock, API supervisor, tray, main window, login item, native dialogs and notifications, IPC handlers, quit confirmation | app (setPath, requestSingleInstanceLock, whenReady, quit, getVersion, getAppPath, isPackaged, on), dialog (showMessageBox, showErrorBox, showOpenDialog), ipcMain.handle, shell (openPath), BrowserWindow, Menu.setApplicationMenu, Notification, app.setLoginItemSettings | "Launched by Windows at sign-in with --hidden"; "Could not change the start-with-Windows setting:"; "Could not write next to the application, so app data is stored in your user profile instead." | Single-instance via flock on the data dir. No window in daemon mode. Login item becomes a systemd --user unit or an XDG autostart .desktop file. Dialogs and notifications map to Tauri dialog plugin and D-Bus notifications. Tray maps to Tauri tray or StatusNotifier. |
| electron/main/updater.cjs | 101 | Hands a checked, staged update to resources/scripts/apply-update.ps1. Copies the script to a temp folder, writes plan.json, starts PowerShell through cmd | child_process.spawn; original-fs (so app.asar is treated as a file); process.execPath; process.env.ComSpec; os.tmpdir | "const powershell = path.join(process.env.SystemRoot \|\| \"C:\\Windows\", \"System32\", \"WindowsPowerShell\", \"v1.0\", \"powershell.exe\");"; "const inner = `start \"\" /B ...`"; "contains a \"%\", which Windows' command line can't pass on safely"; "A child started the usual way is killed with its parent (Node ties its children to a job object...)" | Replace with a Rust or shell updater that runs directly, no cmd hop. Linux can rename over a running binary, then restart the unit with systemctl. Keep the plan.json and rollback logic. |
| electron/main/apiSupervisor.cjs | 271 | Forks the API child (src/server/index.js) with IPC, passes GHP_* env, restarts after a delay, stops the child, reports state events | child_process.fork, execFile; IPC channel (grep only, not fully read) | "Windows has no meaningful SIGTERM for a forked child, so ask over IPC." | Replace with a systemd service or a Rust supervisor. Stop by IPC message, then SIGTERM. Env var names (GHP_DATA_DIR, GHP_RESOURCE_ROOT, GHP_PORT, GHP_APP_EXE, GHP_SELF_UPDATE) are the contract to keep. |
| electron/main/paths.cjs | 101 | Chooses the data dir (flag, env, portable folder beside the exe, else %APPDATA%\GodlyPanel), the secrets dir (.godlypanel-secrets beside it), and the resource root | app (isPackaged, getAppPath, getPath("appData")), process.resourcesPath | "Resolves data dir, preferring a portable layout beside the .exe." ; "If it isn't writable (unzipped into Program Files, say), fall back to %APPDATA% rather than failing to boot." ; "const beside = app.isPackaged ? path.join(path.dirname(process.execPath), \"data\")" | XDG dirs: $XDG_DATA_HOME/godlypanel for data and $XDG_CONFIG_HOME for secrets, or a /var path for a daemon. Keep the --data-dir and env override. Drop the portable-beside-exe mode or keep it for AppImage. |
| electron/main/tray.cjs | 41 | Tray icon with a context menu (API state, Open, Restart API, Quit). Double-click opens the window | Tray, Menu.buildFromTemplate, nativeImage.createFromPath / createEmpty, tray.on("double-click") | None quoted. Icon path comment: "It used to point at build/tray.png, which was neither created nor packaged, so the tray icon was blank" | Tauri tray API or StatusNotifier via ksni / libappindicator. Double-click is not reliable on Linux trays, so the menu item is the real entry point. |
| electron/main/windows.cjs | 89 | Creates the main BrowserWindow (1440x900, min 900x600, #121212), sandboxed, no webview, denies all permissions, opens external links in the OS browser | BrowserWindow, shell.openExternal, app.isPackaged, session.setPermissionRequestHandler, session.setPermissionCheckHandler, webContents.setWindowOpenHandler, on("will-navigate" / "will-redirect"), app.on("web-contents-created") | None Windows-specific in code. devTools flag: "devTools: !app.isPackaged \|\| process.env.GP_DEVTOOLS === \"1\"" | Tauri WebviewWindow with the same origin lock. Tauri permission model replaces session handlers. Deny all capabilities, as now. |
| electron/main/urlRules.cjs | 23 | Pure URL helpers: isOurOrigin (exact origin match) and externalLink (http/https only) | None (pure JS, no Electron) | None | Reuse as-is in Rust (url crate) or in the UI. Already Electron-free. |
| electron/preload.cjs | 19 | contextBridge exposes window.godlyPanel: isDesktopApp, getInfo, openDataFolder, pickFolder, pickFile, openFolder, restartApi, getApiState, onApiState | contextBridge.exposeInMainWorld, ipcRenderer.invoke, ipcRenderer.on, ipcRenderer.removeListener | None | Tauri invoke commands with the same names (app:info, app:pickFolder, app:pickFile, app:openFolder, api:restart, api:state). The UI calls window.godlyPanel and needs a shim. |
| electron/tray.png | binary | Tray icon, also used as the window icon | n/a | n/a | Reuse as PNG for the Linux tray and window icon. |

## 2. resources/scripts/*.ps1 and other Windows script files

| File | LOC | Purpose | Callers (grep) | Inputs / outputs | Linux equivalent (one line) |
|---|---|---|---|---|---|
| resources/scripts/apply-update.ps1 | 176 | Waits for the app to exit, closes stray app processes, swaps the top level of the app folder by rename, starts the new version, waits for a health file, rolls back if it does not come up | electron/main/updater.cjs (copied to temp and run with plan.json); tests/api/applyUpdateScript.test.js; tests/api/selfUpdate.test.js; tests/real/self-update.mjs | In: plan.json path (appDir, exePath, exeArgs, stageDir, mode, version, oldVersion, parentPid, dataDir, logFile, resultFile, healthFile, cleanup, healthTimeoutSec). Out: logs/update.log, state/update-result.json, state/update-health.json | `systemctl stop godlypanel; mv app app.old; mv stage/* app/; systemctl start godlypanel; poll health.json; roll back on failure` |
| resources/scripts/firewall-rules.ps1 | 56 | Lists every enabled inbound allow rule in Windows Defender Firewall through the HNetCfg.FwPolicy2 COM object (read only) | src/server/services/firewallCheck.js (SCRIPT = resolveResource("scripts/firewall-rules.ps1")); tests/helpers/winshim/winshim.mjs line 148 (stub returns "[]") | In: none. Out: JSON array of { name, profile, protocol, localPort, program, package, service, remote, localAddress, interfaces, interfaceType, restricted } | `nft list ruleset` or `firewall-cmd --list-all-zones` / `ufw status verbose`, parsed to the same JSON shape |
| resources/scripts/launch-hidden.ps1 | 32 | Starts a game server's start script (cmd.exe /c script.bat) as an independent hidden process with Start-Process -WindowStyle Hidden | src/server/services/serverControl.js (LAUNCH_HIDDEN_SCRIPT, line 14; comments at lines 93-155); tests/helpers/winshim/winshim.mjs line 147 | In: -ScriptPath, -WorkingDir. Out: none (child process) | `setsid -f sh -c 'cd "$WD" && exec "$SCRIPT"' >>log 2>&1` (or a systemd unit per server) |
| resources/scripts/process-resource-sample.ps1 | 73 | Samples per-process CPU% (two 1 s samples from Win32_PerfFormattedData_PerfProc_Process), WorkingSet RAM, command line, and TCP LISTEN ports per PID | src/server/services/serverResourceStats.js (SAMPLE_SCRIPT, line 8); tests/helpers/winshim/winshim.mjs line 150 | In: none. Out: JSON array of { ProcessId, Name, CpuPercent, RamMB, CommandLine, ListeningPorts[] } | Read /proc/PID/stat (utime+stime delta over 1 s), /proc/PID/status VmRSS, /proc/PID/cmdline, and /proc/net/tcp{,6} inode-to-PID map (or `ss -ltnp`) |
| resources/scripts/window-control.ps1 | 208 | Hides or restores taskbar windows that game servers open. Uses user32 P/Invoke (EnumWindows, ShowWindow SW_HIDE and SW_SHOWMINNOACTIVE, GetWindowLong tool-window bit). Keeps state in a JSON file, guarded by a named mutex "Local\GodlyPanelWindowControl" | src/server/services/serverWindows.js (CONTROL_SCRIPT, line 24); tests/helpers/winshim/winshim.mjs line 149 (stub returns {"changed":0}) | In: -SpecFile (JSON array of { key, names[], cmdContains, roots[], cancelFlag }), -Action hide or show, -Seconds, -StateFile. Out: stdout {"changed":N} | X11: `xdotool search --pid PID` then `xdotool windowminimize` / `windowmap`. Wayland: no portable equivalent. Headless server: drop the feature. |
| resources/templates/neoforge/start.bat | 33 | Generated by ServerPackCreator 8.1.2 (LGPL-2.1 header). Runs start.ps1 through PowerShell -ExecutionPolicy Bypass | src/server/data/gameTemplates.js lines 896, 957 (copied into server folders as start.bat); tests/api/*.test.js use start.bat as fixtures | In: %1 argument. Out: runs start.ps1 | `#!/bin/sh` wrapper: `exec pwsh -File start.ps1 "$@"`, or a start.sh port |
| resources/templates/neoforge/start.ps1 | 820 | Generated Minecraft NeoForge/Forge/Fabric/Quilt launcher (LGPL-2.1 header). Finds or installs Java through Jabba, runs installers, downloads files, runs `java` via `CMD /C`, writes the run command | src/server/data/gameTemplates.js lines 896, 958 (copied to server folders); start.bat calls it | In: variables.txt (ConvertFrom-StringData). Out: runs the Minecraft server. Uses Invoke-WebRequest, ConvertFrom-JSON, CMD /C, `$home\.jabba\jabba.ps1`, Get-Command | start.sh, using curl, java, and an installed JDK or SDKMAN |
| resources/templates/neoforge/install_java.ps1 | 92 | Installs a JDK through Jabba (downloads and runs jabba.ps1, then `jabba install` and `jabba use`) (LGPL-2.1 header) | src/server/data/gameTemplates.js lines 957-966 (copied to server folder); dot-sourced by start.ps1 (". .\install_java.ps1") | In: variables.txt keys JABBA_INSTALL_URL_PS, JABBA_VERSION, JDK_VENDOR, RECOMMENDED_JAVA_VERSION. Out: a JDK under %USERPROFILE%\.jabba | Jabba also runs on Linux; alternatively `apt install openjdk-21-jdk` or `sdk install java` |
| tests/desktop/taskbar.ps1 | 39 | Lists visible taskbar windows as "process\|title" through EnumWindows P/Invoke | tests/desktop/helpers.js line 10 (TASKBAR) | In: none. Out: lines of "name\|title" | `wmctrl -lp` (X11 only). Not needed on a headless daemon. |
| tests/real/windows-probe.ps1 | 57 | Lists taskbar windows with handle, pid, name, path, parent, and title; prints a JSON array. Used before and after a game start to see what it opened | tests/real/conformance.mjs line 69 (PROBE) | In: none. Out: JSON array of { handle, pid, name, path, parent, title } | `wmctrl -lpG` plus `/proc/PID/exe` for the path (X11 only) |

Other Windows-only file outside scripts/ and resources/: tests/clean-machine/smoke.mjs (315 LOC) runs the packaged zip on a clean Windows machine (CI only).

## 3. scripts/ (build, dev, release tooling)

| File | LOC | Purpose | Windows-only? | Notes |
|---|---|---|---|---|
| scripts/afterPack.cjs | 31 | electron-builder afterPack hook. Deletes unused Chromium DLLs (dxcompiler.dll, dxil.dll, vk_swiftshader*.dll, vulkan-1.dll, d3dcompiler_47.dll) | Yes | Linux build uses different Chromium files (.so); the list would need rewriting. |
| scripts/audit-prod.mjs | 74 | Runs npm audit on shipped deps; fails on high or critical unless listed in .github/audit-allowlist.json | No | Cross-platform. |
| scripts/build-guides.mjs | 66 | Writes docs/ guides from ui/src/help; --check mode for CI | No | Cross-platform. |
| scripts/check-doc-links.mjs | 54 | Checks relative links and anchors in README, SECURITY, CONTRIBUTING, docs/*.md | No | Cross-platform. |
| scripts/dev.mjs | 17 | Starts Electron with ELECTRON_RUN_AS_NODE removed from env (npm start / npm run dev) | No | Works on Linux with Electron. |
| scripts/i18n-add.mjs | 24 | Merges keys into ui/src/locales/en.json, refusing clashes | No | Cross-platform. |
| scripts/i18n-check.mjs | 125 | Checks translations against en.json and writes the en-XA pseudo-locale | No | Cross-platform. |
| scripts/make-update-key.mjs | 26 | Generates an Ed25519 key pair; writes the private key to the home folder with mode 0o600 | No | Mode bits are not enforced on Windows. |
| scripts/make-update-payload.mjs | 59 | Builds dist/GodlyPanel-<v>-app.zip (resources folder plus update-manifest.json with per-file SHA-256) and dist/update-info.json | No | Uses src/server/util/tarZip.js, which calls System32\tar.exe on Windows (see section 4). Path separators already normalised to "/". |
| scripts/measure-compression.mjs | 121 | Benchmarks zip, zstd, xz, and 7z using the full path to System32\tar.exe (bsdtar 3.8.9) | Yes | Hard-coded System32\tar.exe; on Linux use /usr/bin/tar. |
| scripts/release-manifest.mjs | 21 | Writes dist/update-manifest.json (format 1, version, electron, full and app entries with size and SHA-256) | No | Cross-platform. |
| scripts/sign-update.mjs | 39 | Signs update-manifest.json with the Ed25519 private key (UPDATE_SIGNING_KEY or --key) into update-manifest.json.sig; refuses a key that does not match the built-in public key | No | Cross-platform. Verification key is in src/shared/updateKey.js (23 LOC, not read in full). |
| scripts/test-files.mjs | 41 | Lists unit and API test files; "windows" mode selects files that need real Windows tools | Partly | Its match rules name tar.exe, System32, and the taskbar helpers. |

## 4. Packaging, updater, signing, and workflows

### 4a. package.json "build" section and electron-builder

| Item | Value (as read) | Produces | Linux change needed |
|---|---|---|---|
| appId / productName | com.godlypanel.app / GodlyPanel | Identity of the packaged app | Keep; also used for .desktop and AppStream IDs |
| asar | true | app.asar inside resources | No change |
| win.target | zip, arch x64 only | dist/GodlyPanel-<version>-win.zip (name taken from the release workflow glob; no artifactName set in package.json) | Add linux targets (AppImage, deb, rpm, or tar.gz). Add a systemd unit file and install paths |
| win.icon | build/icon.png (PNG, 39090 bytes) | Embedded Windows icon | Use the same PNG for the .desktop icon |
| extraResources | resources -> resources/; data/portable.txt -> ../data | Scripts and templates land in resources/ beside app.asar | Scripts become Linux equivalents or are dropped; keep the data folder seed |
| afterPack | scripts/afterPack.cjs | Deletes Windows DLLs | Rewrite for Linux Chromium files |
| electronLanguages | en-US | Trims locale packs | No change |
| No NSIS, MSI, or nsis config | none | No installer; the zip is the only shipped artifact | Linux packages are new work |
| devDependencies | electron ^44.10.1, electron-builder ^26.15.3 | Build tools | No change |

Other packaging output: dist/builder-debug.yml (electron-builder debug output, Windows x64 file patterns) and dist/win-unpacked/ (unpacked app folder).

### 4b. SignPath

| File | Content | What it signs | Linux change |
|---|---|---|---|
| .signpath/artifact-configuration.xml (10 LOC) | zip-file > pe-file path="GodlyPanel.exe" > authenticode-sign | Only GodlyPanel.exe in the zip. The Electron DLLs already carry their publisher signature | Authenticode is Windows-only. Linux packages need GPG or minisign signing, or none. |
| .github/workflows/release.yml, "Sign it with SignPath" step | Gated on vars.SIGNPATH_ORGANIZATION_ID; project-slug godlypanel; signing-policy-slug release-signing | Replaces the zip with signed/*.zip | Remove or replace with a Linux signing step |

### 4c. Update manifest and signature

| File | Written by | Content | Linux change |
|---|---|---|---|
| dist/update-manifest.json | scripts/release-manifest.mjs | format 1, version, electron, full{name,size,sha256}, app{name,size,sha256} | Add .deb, .rpm, AppImage or tar.gz entries; path names change |
| dist/update-manifest.json.sig | scripts/sign-update.mjs | Ed25519 signature (node:crypto generateKeyPairSync "ed25519") over the manifest bytes. Key comes from secret UPDATE_SIGNING_KEY | Keep Ed25519 (cross-platform). Verification key stays in src/shared/updateKey.js |
| dist/GodlyPanel-<v>-app.zip | scripts/make-update-payload.mjs | resources/ folder plus update-manifest.json with per-file SHA-256 | Works on Linux once tarZip.js stops requiring System32\tar.exe. May become tar.gz |
| dist/update-info.json | scripts/make-update-payload.mjs | version, electron, appZip name | No change |
| src/shared/updateKey.js (23 LOC) | Committed | Trusted public key(s) | No change |

### 4d. GitHub workflows (.github/workflows)

| File | LOC | Triggers | Jobs and runners | Produces | Linux change needed |
|---|---|---|---|---|---|
| release.yml | 119 | Tag v*, or manual dispatch | tests (reuses test.yml, ui false); package on windows-latest (npm run setup, npm run package, make-update-payload, upload-artifact GodlyPanel-unsigned); publish on ubuntu-latest (SignPath if set, release-manifest, sign-update, softprops/action-gh-release) | Release files: GodlyPanel-*-win.zip, GodlyPanel-*-app.zip, update-manifest.json, update-manifest.json.sig. Prerelease if the tag contains "-" | Package job needs a Linux build target. Attach .deb/.rpm/AppImage/tar.gz. Replace the SignPath step with a Linux signing step |
| test.yml | 213 | push to main, pull_request, workflow_call (ui input) | shards (ubuntu, 4 parts, node --test); windows (windows-latest, 2 parts; real-tools tests only on PRs, all on main); ui-unit (ubuntu, vitest, build-guides --check); ui-build (ubuntu, uploads ui/build); ui (ubuntu, 3 browser suites, Chrome via GP_CHROME); test aggregator | Pass or fail only; ui-build artifact for 1 day | Windows shard stays for Windows-only tests; add a Linux desktop-shell job; aggregator stays |
| clean-machine.yml | 56 | workflow_dispatch with conan input | windows-latest: npm run setup, npm run package, node tests/clean-machine/smoke.mjs <zip> (smoke.mjs is 315 LOC) | clean-machine-results artifact (screenshots, logs, 14 days) | Needs a Linux equivalent (fresh VM or container with a .deb or AppImage, systemd) |
| audit.yml | 30 | push to main, PR, weekly cron (Mon 06:17 UTC), dispatch | ubuntu-latest; node scripts/audit-prod.mjs | Pass or fail only | No change |
| dependabot.yml | 25 | weekly | npm for /, npm for /ui, github-actions | Dependabot PRs | No change |

### 4e. Other repo-root items

| Path | Notes |
|---|---|
| Microsoft/Windows/PowerShell/ModuleAnalysisCache | Folder in repo root. Purpose UNKNOWN (not read); not referenced by any file found in this inventory |

## Notes

- The shipped package is a portable zip only. electron-builder has no NSIS, MSI, or AppImage target, so there is no installer to replace on Linux.
- The updater does not use electron-updater. It is custom: an Ed25519-signed manifest and an app-only zip, applied by apply-update.ps1.
- apply-update.ps1 closes processes only when their full path equals the app's own exe. A Linux port must keep that rule so stray game servers are never killed.
- The updater comment says a child "is killed with its parent (Node ties its children to a job object...)". The cmd start /B hop exists only to escape that job object. A Linux daemon can drop it entirely.
- scripts/make-update-payload.mjs and src/server/util/tarZip.js both run System32\tar.exe (bsdtar). A comment says Git for Windows' GNU tar on PATH "can't write zips", so the Linux port must choose a tar binary explicitly and may change the update zip format.
- start.bat and start.ps1 are copied from the game-template data (src/server/data/gameTemplates.js) into each Minecraft server folder. They are server-side content, so they belong in the server-port inventory rather than the Electron one.
- window-control.ps1 is the only script that edits other programs' windows (user32 SW_HIDE and SW_SHOWMINNOACTIVE). It has no clean Linux equivalent beyond X11 tools.
- The CI test suite already runs on Linux (ubuntu) through a Windows stand-in layer (tests/helpers/winshim) that stubs firewall, window-control, and resource-sample scripts. This is a head start for a Linux port.
- Signing is Windows-only today: SignPath signs GodlyPanel.exe only. Nothing signs Linux packages, and the Ed25519 update signature is the only cross-platform trust step.
- The Linux packaging target is not configured anywhere in the repo. Electron is pinned at ^44.10.1, and the release workflow builds on windows-latest.
