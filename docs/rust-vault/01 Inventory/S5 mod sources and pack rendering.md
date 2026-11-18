---
tags: [inventory, s5]
---
# S5 mod sources and pack rendering

Read-only inventory of the Node code (branch `s0-foundations`, HEAD `ff9ce91`). Paths are under `C:\GodlyPanel`. Line numbers are as read. Items marked UNKNOWN were not settled by the code read.

## 1. Mod sources (`src/server/services/modSources/`)

### Shared interface and registry
- Provider object: `{ id, label, hosts | hostsFor(ref), needs?, resolve(ref, ctx), search?(query, ctx), assets?(ref, ctx), install?(server, ref, ctx) }`. `resolve` returns `{ source, ref, name, version, side: "both"|"client"|"server", files: [{ url, name, size?, sha1?|sha256?|sha512? }], dependencies: [{ source, ref }] }`. Providers never download; the installer does.
- Registry: `providers` Map, `registerProvider` (index.js:19-28) refuses a missing id or resolve, and a duplicate id. Registration order: index.js:39-45 (workshop, thunderstore, modrinth, url, curseforge, github). `KNOWN_SOURCES` index.js:15. `getProvider` index.js:30-33.
- `detectSource(input)` (index.js:125-150) only reads text. Input is trimmed, capped at 2048 chars, and refused on control characters.
  - Bare 3-12 digits: workshop (index.js:134).
  - https only, no user or password, default port (index.js:59-70).
  - Exact host match (index.js:85-122): `steamcommunity.com` `/sharedfiles|workshop/filedetails?id=N` → workshop; `thunderstore.io/c/<c>/p/<owner>/<name>` → thunderstore `owner-name`; `modrinth.com/(mod|plugin|datapack|resourcepack|modpack|shader)/<slug>` → modrinth; `curseforge.com/<game>/<cat>/<slug>` → curseforge (slug); `github.com/o/r[/releases[/latest|/tag/T]]` → github `o/r[@T]`.
  - Any other https URL whose path ends .zip/.jar/.dll/.pak/.vpk and whose host is not local or a raw IP (index.js:75-81, 118-120) → url.
  - Non-URL text with no `/`: `Owner-Name[-x.y.z]` → thunderstore (index.js:139-149).
- Shared helpers: `http.js` (TIMEOUT_MS 20 s L4; MAX_ANSWER_BYTES 5 MiB L6; `readCapped` L10-20). `netGuard.js` `guardedFetch` (L95-156), described below.
- Retries, 429 handling, and caching: none in any provider (grep of modSources and modUpdates for 429/retry/cache: no hits). Each API call is one attempt with a 20 s timeout.

### Per-source facts

| Provider (file) | Base URL (env override) | Calls | Auth | Fields read | Compat filter |
|---|---|---|---|---|---|
| workshop (workshop.js:5-18) | none; no network in resolve | none | none | none; ref must match `^\d{3,12}$` (L11) | none |
| thunderstore (thunderstore.js) | `https://thunderstore.io` (GHP_THUNDERSTORE_API, L12) | `GET /api/experimental/package/{owner}/{name}/` (L26) | none | `latest{version_number, download_url, dependencies}`, `versions[]` (pinned lookup L50-53), `full_name` (must match FULL_NAME L9) | none; pinned version must exist (404 otherwise) |
| modrinth (modrinth.js) | `https://api.modrinth.com/v2` (GHP_MODRINTH_API, L11) | `GET /project/{slug}` (L90); `GET /project/{slug}/version?loaders=[..]&game_versions=[..]` (L93-96); `GET /search?query&limit=10&facets` (L120-127) | none | project: `title`, `server_side`, `client_side`. version: `version_number`, `version_type`, `loaders`, `game_versions`, `date_published`, `files[]` (`primary`, `url`, `filename`, `size`, `hashes.sha512` required L71), `dependencies[]` (`dependency_type=="required"`, `project_id` slug-checked L102-104). search: `slug`, `title`, `description` (cut to 200) | loaders and game_versions re-checked client-side (L54); release preferred, newest by date (L62-63) |
| curseforge (curseforge.js + curseforgeClient.js) | `https://api.curseforge.com/v1` (GHP_CURSEFORGE_API, curseforgeClient.js:8) | `GET /mods/{id}` (L60) or `GET /mods/search?gameId&slug` (L63-66, exact slug match L65); `GET /mods/{id}/files?pageSize=50&gameVersion&modLoaderType` (L75-79) | `x-api-key` header (curseforgeClient.js:22) | project `id`, `name`; files `id`, `fileName`, `isAvailable`, `downloadUrl`, `fileDate`, `releaseType` (1 = release), `gameVersions` (Client/Server tags), `hashes[{algo:1, value}]` (SHA-1), `dependencies[{relationType:3, modId}]`, `fileLength`, `displayName` | `gameVersion`; `modLoaderType` forge=1 fabric=4 quilt=5 neoforge=6 (curseforge.js:21-26); game id default 432 (L10) or `ctx.curseforgeGameId` |
| github (github.js) | `https://api.github.com` (GHP_GITHUB_API, L26) | `GET /repos/{o}/{r}/releases/latest` or `/releases/tags/{tag}` (L82) | `Authorization: Bearer` from `ctx.secrets.githubToken` or `getSecrets().githubToken` (L49-58), API only | `tag_name`, `draft`, `prerelease` (unpinned draft/prerelease refused L85-87), `assets[]` (`name`, `browser_download_url`, `size`, `digest` "sha256:..."), sibling `<name>.sha256` (≤4096 B, read via guardedFetch L117-135) | default suffixes .jar/.zip (L22); `archive`→.zip (L92-95); excludes `-sources.jar`, `-javadoc.jar`, `-dev.jar` (L20); `ctx.assetName` exact pick (L108); more than one match gives 409 `choose_asset` with names (L141-143) |
| url (url.js) | none; the link itself | none (download only) | none | file name = last path segment, decoded, else "download" (L11-18) | none; `ctx.trusted === true` required (L28) |

### Installer (`modSources/installer.js`)
- `installFromSource(server, source, ref, ctx)` (L116-138). Providers with `install` (workshop, thunderstore) are delegated to directly (L119-127).
- Otherwise `installOne` (L49-108), recursive:
  - Cycle guard: `seen` Set of `source:ref` (L53-55).
  - Limits: depth 6 (L13), 25 mods (L15), 8 files per mod (L16). Errors `too_many_dependencies` and `too_many_files`.
  - Client-only mod: 409 `client_only` at depth 0, skipped as a dependency (L69-73).
  - Dependencies first (L75-77). Then the mod's own files (L86-88).
  - Each file: `installFile` (L20-46). mkdtemp, then `downloadVerified` with `guardedFetch({hosts, fetchImpl})` (L27-37), 512 MiB cap (L17), checksum from sha512/sha256/sha1 (L24-26), size exact (L53 of downloadVerified). No checksum → `unverified` list (L39). Then `installUpload` (L41), then temp removed.
  - `skipInstalled` on a dependency: `already_installed` skips that mod and rolls back only its own files (L89-98).
- Rollback on any failure: every name this call installed is removed, newest first (L129-135).
- Result: `{ installed, unverified, mods[{source, ref, name, version, side, installed, dependencyOf}], skipped }`.

### Download guard (`netGuard.js`)
- Loopback test hook: `GHP_MODSOURCE_ALLOW_LOOPBACK=1` (L15-17), which also allows http and 127.0.0.1 (L96-98, L113).
- Per hop (`checkTarget` L101-134): URL parses; https only; no credentials; no explicit port (outside loopback); host must be in the provider's list (L97, L112); literal IP checked; names resolved with `dns.lookup({all:true})` and every answer checked (L122-132). Refusal text is one constant (L9).
- Private ranges: `privateV4` L19-26 (0/8, 10/8, 127/8, 100.64/10, 169.254/16, 172.16/12, 192.168/16, 224+). `privateV6` L54-66 (unspecified/loopback/v4-compatible, ::ffff: mapped checked as v4, fc00::/7, fe80::/10, ff00::/8). Unreadable address is private (L75-82).
- Redirects: `redirect: "manual"` overridden on every call (L142). Each Location is re-checked. Max 3 hops (L95, L146). Allowed status codes 301/302/303/307/308 (L11).
- API calls (CurseForge, GitHub) use `redirect: "error"` and do not use the guard (curseforgeClient.js:23, github.js:62).
- Modrinth and Thunderstore API calls use the default fetch redirect policy, with no guard (modrinth.js:20, thunderstore.js:26-28).

### Dependency, compat, placement (cross-cutting)
- Modpack and mod compat context: `modInstallContext` (modService.js:123-136) gives `loader` and `gameVersion` from the Minecraft modpack's `variables.txt` (`MINECRAFT_VERSION`, `MODLOADER`; parsed L93-117, loaders set L89, version regex L90). Passed to modrinth and curseforge. Not used by github, thunderstore, workshop.
- Placement (modService.js:138-151): `modsDirOf` = `install` or `working` base plus `dir.rel` from `MOD_TEMPLATES`. Checked by `assertWithinAllowedRoots`.
- `installIntoFolder` (modService.js:252-284): type must be in `accepts`, else 400 `wrong_type`. Plain file → copy (existing: 409 `already_installed` if `keepExisting`, else replaced). Zip → unpack; one top-level folder is kept, else a folder named after the zip; existing folder → 409.
- Disable: rename to `<name>.disabled` (modService.js:286-298). Remove: by name only, no path (L300-307).
- Lock: `modLock` file at `dataDir/modlocks/<sha256(serverName)[:24]>.json` (modLock.js:27-30). `recordInstalled` (modRecord.js:13-59) writes id = `source:ref-without-@pin` (modLock.js:50-54; a url id is `url:<whole ref>`), `names`, per-file hashes (`hashEntry`), and `dependencyOf` parents.
- Update check (modUpdates.js:89-93): first 50 lock entries, 3 at a time. Status `update`, `current`, `manual` (url, workshop, or a choose_asset answer), or `error`. Nothing is downloaded.
- Apply update (modUpdates.js:111-176): copy old files to a temp stage, remove them, install with `skipInstalled`, record. On failure, remove the new files, restore the stage, and restore the lock. Rejects if the lock names are unsafe (L122-124).

### Per-game source lists (`src/server/data/modTemplates.js`)
- `minecraft-modpack` (L39-46): modrinth, curseforge, github, url; `.jar`; `working/mods`.
- `7days` (L47-54): github, url; `archive`; `working/Mods`.
- `palworld` (L55-62): github, url; `.pak`; `working/Pal/Content/Paks/~mods`.
- `conan` (L63-71): workshop, url; `.pak`; appId 440900 (L66); `working/ConanSandbox/Mods`.
- `valheim` (L72-81): thunderstore, github, url; `.dll`, `archive`; framework `denikson/BepInExPack_Valheim` (L79); `working/BepInEx/plugins`.
- `ark-ase` (L82) and `ark-asa` (L83): `script-ids`, no sources.
- `collectModBlocks` (L26-36) validates game-module mod blocks against `KNOWN_SOURCES`.

## 2. Routes, flows, tests

### Mount and gates
- `panelRoutes.js:48`: `router.use("/api", requireRole("admin"), modsRoutes)`. Every mods route is admin-only.
- `permissionCatalog.js:20,53` declares `mods.manage`, but nothing in `src/server` checks it (grep). Moderators are refused by the admin gate.
- `change()` (routes/mods.js:64-76): under `runOperation`, refused 409 `server_running` unless `isFullyStopped`.

### Mods routes (`src/server/routes/mods.js`; base `/api/server/:serverName`)

| Method and path | Body | Response | Lines |
|---|---|---|---|
| GET `/mods` | none | `{supported, adapter, label, note, accepts, sources, loader?, appId?, community?, directory, frameworkInstalled?, mods[{id,name,enabled,type,sizeBytes,modified}]}` | 78-84 |
| POST `/mods/upload` | multipart `mod`, ≤500 MB | `{success, installed[]}` | 86-94 |
| POST `/mods/install` | `{input ≤2000, trusted?, assetName?}` | `{success, installed, unverified, skipped}`; 400 `bad_input`, `unrecognised`, `source_not_supported` (with `accepted`); ModError codes (409 `choose_asset` with `details.assets`, 409 `client_only`, 400 `untrusted_address`) | 116-139 |
| GET `/mods/lock` | none | `{entries, drift{changed,missing,untracked}, orphans}` | 141-151 |
| GET `/mods/updates` | none | `{updates[{id,name,source,ref,current,latest,status,error?,dependency}]}` | 154-160 |
| GET `/mods/manifest` | none | `buildManifest` (clientPack.js:149) | 163-169 |
| GET `/mods/client-pack?format=zip\|list\|mrpack` | none | file download | 173-188 |
| GET / PUT `/mods/share` | PUT `{enabled}` | `{enabled, token, createdAt, path, mrpack}` | 195-222 |
| POST `/mods/share/rotate` | none | share body | 224-233 |
| POST `/mods/update` | `{id ≤600}` | `{success, updated{id,from,to}, installed, unverified, skipped}` | 237-252 |
| POST `/mods/workshop` | `{id}` | `{success, installed}` | 254-256 |
| POST `/mods/thunderstore` | `{package}` | `{success, installed}` | 258-260 |
| POST `/mods/script-id` | `{id}` | `{success, installed, ids}` | 262-264 |
| PUT `/mods/enabled` | `{id, enabled}` | `{success}` | 266-274 |
| POST `/mods/remove` | `{id}` | `{success}`; also forgets the lock name | 276-284 |

Public, token-only (`/api/pack/:token/...`, mounted communityListener.js:232; routes/communityPack.js:66, 107, 108, 110): `manifest.json`, `mod-pack.zip`, `mod-list.txt`, `mod-pack.mrpack`. A per-IP rate window answers 429 `rate_limited` (communityPack.js around L56-58). The link token is the only credential.

### Modpack and server creation routes (`src/server/routes/api.js`, all admin)
- POST `/uploads/modpack` (api.js:523): multipart `modpackZip`, ≤500 MB (api.js:516). Returns `{uploadId, mcVersion, modLoaderFamily, modLoaderVersion, modCount, hasOverrides, packName}`. Unsupported loader → 400. Upload id `modpack-<ms>-<8 hex>` (modpackService.js:24).
- GET `/templates` (api.js:557): listing from packs and JS templates.
- POST `/servers` (api.js:574-587): `{templateId, ...params}` → `{success, jobId}`. 409 for `steamcmd-not-installed`, `zip-download-not-accepted`, `web-download-not-accepted`.
- GET `/servers/create/:jobId` (api.js:589).
- Settings: PUT `/api/settings/secrets` allowlist includes `curseForgeApiKey` (routes/settings.js:86). Stored in the secrets store (config/secretsStore.js:25; legacy env `CURSEFORGE_API_KEY` at :65).

### Modpack create flow (`gameTemplates.js:901-1034`, `serverCreationService.js:445-690`)
1. `extractModpackZip` (modpackService.js:97-121): zip-slip check before writing (`assertSafeEntries` L39-56), entries ≤50,000 (L20), declared unpacked ≤8 GiB (L19, 46). `parseManifest` (L62-91) reads `minecraft.version`, `modLoaders[primary].id` split at the first dash, `files[{projectID, fileID}]`, `overrides`, `name`.
2. `resolveParams` re-reads the saved manifest (gameTemplates.js:940-955) and refuses unsupported loaders.
3. `runJob`: no SteamCMD. Copies `start.bat`, `start.ps1`, `install_java.ps1` (gameTemplates.js:956-967). `buildExtraFiles` writes `variables.txt`, `eula.txt`, `server.properties` (L968-976; `buildVariablesTxt` L91, `buildServerProperties` L128).
4. `postWrite` (gameTemplates.js:981-1016) runs `resolveAndDownloadMods` (modpackService.js:192-310):
   - POST `${api}/mods/files` with `{fileIds}` in chunks of 50 (L212-234), `x-api-key` header, raw fetch with no guard.
   - Concurrency 5 (L32). Client-only files skipped (L252-260), by `isClientOnly` (L187-190).
   - File name must be plain (L262). Address must be https (L269). Raw fetch with default redirects (L270). 1 GiB cap (L15, 277). `.partial` then rename (L266, 282). No checksum.
   - Failures returned as warnings (gameTemplates.js:1002-1007). Then overrides copy (`installOverrides` L134-140), then `cleanupUpload`.
5. `buildServerEntry` (gameTemplates.js:1017-1033). Paths hard-coded with `\\` (L988, 1026-1031).

### Client mod pack (`src/server/services/clientPack.js`)
- `buildManifest` (L149), `defaultFormat` (L155), `supportsMrpack` (L160), `canMakeMrpack` (L165-170, requires gameVersion), `buildClientPack` (L285-310): zip, list, or mrpack.
- mrpack: `modrinth.index.json` lists Modrinth files; other mods are bundled (L211-249). Modrinth resolve per row, capped by `MRPACK_MAX_LOOKUPS` (L200-205, 223). CDN host `cdn.modrinth.com` (L24).

### Steam Workshop and Thunderstore flows
- Workshop (`installWorkshopItem`, modService.js:369-399): Conan only (adapter check L371). SteamCMD args: `+force_install_dir <scratch> +login anonymous +workshop_download_item <appId> <id> +quit` (L379), 30 min timeout. Success requires the line `Success. Downloaded item <id>` (L380). Finds `.pak` files (depth 6, L384), copies them to the mods folder and appends `*Name.pak` to `modlist.txt` (CRLF, L322-340, L390-391).
- Thunderstore (`installThunderstoreMod`, modService.js:514-525): valheim only. Installs the BepInEx framework if `BepInEx/core` or `winhttp.dll` is missing (L447-476, skips manifest, icon, README, CHANGELOG). Then `installPackage` (L478-512) recurses over dependencies (depth 6, seen set), unpacks to `BepInEx/plugins/<Owner-Name>`.
- Thunderstore downloads: `tsDownload` (modService.js:431-445): `tsTrusted` (L414-422; disabled when GHP_THUNDERSTORE_API is set, L415). Follows redirects (L433), re-checks the final URL (L435), 500 MB cap (L440), 10 min timeout. No checksum.
- ARK script ids: `addScriptId` / `removeMod` rewrite `-mods=` or `?GameModIds=` in the start script (modService.js:529-556, 588-615).

### Tests (file: one line each)
Fake strategy: (a) base-URL env vars (`GHP_CURSEFORGE_API`, `GHP_MODRINTH_API`, `GHP_GITHUB_API`, `GHP_THUNDERSTORE_API`) point at an in-test `http.createServer` on 127.0.0.1, with `GHP_MODSOURCE_ALLOW_LOOPBACK=1`, and the stand-in records requests. (b) Injected `fetchImpl` in `ctx`, `zipDeps`, `webDeps`, or a `resolve` stub. SteamCMD success is not faked anywhere: the Workshop tests check refusals only (`tests/api/mods.test.js:333-338`); the pack install steps take an injected `runSteamCmd` (`packInstall.js`, `runInstallSteps` L286).

Mod sources and installs:
- `tests/unit/modSources.test.js`: `detectSource` cases, registry rules, workshop resolve.
- `tests/unit/modSourceInstaller.test.js`: deps first, per-file guard and checksum, rollback, loopback hook.
- `tests/unit/netGuard.test.js`: `isPrivateAddress`, per-hop checks, redirect limits, injected fetch.
- `tests/unit/curseforgeSource.test.js`: CF stand-in, key header, pins, sha1, redirect refusal, key never in errors.
- `tests/unit/modrinthSource.test.js`: Modrinth v2 stand-in, version choice, required deps, sha512.
- `tests/unit/githubSource.test.js`: API and download stand-in, token only to API, sibling sha256, `choose_asset`.
- `tests/unit/clientOnlyMods.test.js`: CF Client-only files skipped; untagged kept.
- `tests/unit/modUpdates.test.js`: check reports only; apply rolls back byte-for-byte.
- `tests/unit/modLock.test.js`: lock round trip, hostile server names, folder diff.
- `tests/unit/modArchiveLimits.test.js`: archive entry and size caps through `installUpload`.
- `tests/unit/modTemplates.test.js`: `MOD_TEMPLATES` shape, `collectModBlocks` refusals.
- `tests/unit/modpackSafety.test.js`: modpack zip and CF stand-in; zip-slip; upload id as a path.
- `tests/unit/clientPack.test.js`: manifest, zip, list, mrpack; only lock mods; temp cleanup.
- `tests/unit/packShare.test.js`: share token resolution and damaged share file.
- `tests/api/communityPack.test.js`: public pack link; uniform failures; token never logged.
- `tests/api/mods.test.js`: folder drop, enable, remove, Workshop refusals, Thunderstore, GitHub, Modrinth on one stand-in (env at L181), ARK ids.
- `tests/api/uploadsAndLimits.test.js`: modpack upload and id rules.
- `tests/api/zipInstall.test.js`, `tests/api/webInstall.test.js`: consent 409 flows with `zipDeps` and `webDeps`.
- `tests/api/creation.test.js`: create validation, no SteamCMD fetch without consent.

Game packs and rendering:
- `tests/unit/packs.test.js`: replace, generate, when and unless conditions, validation.
- `tests/unit/packSchema.test.js`: pack JSON schema (`docs/game-packs/pack-schema-v1.json`); skipped without ajv.
- `tests/unit/packRuntime.test.js`: CommandLineToArgvW quoting; `-Key="value"` form.
- `tests/unit/packTemplate.test.js`: adapter output vs golden JSON (`tests/fixtures/games-golden.json`).
- `tests/unit/packsParity.test.js`: Windows only; pack argv and config vs old `.bat` and JS output (`games/parity/*.json`).
- `tests/unit/packsListing.test.js`: `/templates` listing from packs.
- `tests/unit/packsWeb.test.js`: `webInstallFromPack`, backup `from_property`.
- `tests/unit/packInstall.test.js`: copy_if_missing, ini_set, refusals.
- `tests/unit/templateConfigs.test.js`: facts found by running real installs.
- `tests/unit/game-terraria.test.js`: the one legacy JS game (Workshop and tModLoader).
- `tests/fixtures/golden/43-minecraft-mods.json`, `tests/fixtures/pack-variants-golden.json`: golden fixtures.

## 3. Game pack rendering at creation time

Pipeline: `games/<id>.toml` → `loadAllPacks` (packs.js:463, validated by `validatePack` packs.js:131, parsed with smol-toml packs.js:446) → cached by `getPack` (packRuntime.js:11-19) → `templateFromPack` (packTemplate.js:47) → `runJob` (serverCreationService.js:445) → `planPack` (packRuntime.js:94-108) → saved `launch` on `servers.json`.

### Operations

| # | Operation | Where | What it does |
|---|---|---|---|
| 1 | Field cleanup | packs.js:475-524 `resolveField` | int: floor, min, then max (clamp, or default with `overflow="default"`); bool; enum; ids (split on separators, workshop ids, comma join); text and password: trim, `strip`, `replace`, `pattern` (throws), `max_len`, control chars removed, `default_from`, `default`, `generate` (random 62-char token, packs.js:527-531), `required` |
| 2 | Ports | packs.js:537-541 | Number or default; out of min/max throws (not a fallback) |
| 3 | derive, compose | packs.js:543-544 | `derive` = number + `add`; `compose` = text with a condition |
| 4 | Template fill | packs.js:548-564 `fill` | `{key}`, `{key\|json}`, `{key\|xml}` (FILTERS L19-22); `{{` and `}}` are literal braces |
| 5 | Launch per OS | packs.js:568-592 `supportsOs`, `buildLaunch` | `[launch.<os>]` overrides the shared `[launch]`; no exe for the OS throws |
| 6 | Args | packs.js:581-588 | shared `args`, then `args_if` (`when`/`unless` AND logic, condOk L56); inline `{when, arg}` entries in `args` |
| 7 | Env | packs.js:589-590 | `[launch.env]` values filled |
| 8 | exe and cwd | packRuntime.js:94-108 | cwd = install root + `launch.cwd`; exe relative to cwd; bare name (no slash, no extension) resolved on PATH on the same OS only (packRuntime.js:67-83) |
| 9 | argv quoting | packRuntime.js:37-64 | CommandLineToArgvW rules; `-Key=value` quotes only the value |
| 10 | Config files | packs.js:595-623; packTemplate.js:118-121 | `lines` kind (strings, `{text, when}`, `each`+`sep`) or `ini` kind (`[section]` + defaults); CRLF default, `eol="lf"`; path filled and checked; written by serverCreationService.js:612-618 |
| 11 | Warnings | packs.js:626-628; packTemplate.js:123-126 | `[[warning]]` text shown after writing |
| 12 | Hand-launch `.bat` or `.sh` | packTemplate.js:88-115; serverCreationService.js:518-522 | `cd /d "%~dp0<cwd>"`, `start /MIN "<title>" <exe> <args>` (title strips `"%&\|<>^!`, windowTitle L17); `%` doubled; `.sh` on Linux. Written, but the panel does not run it for packs |
| 13 | Entry fields | packs.js:636-657; packTemplate.js:128-158 | `host` 127.0.0.1; `port`; `queryPort`; `sessionName`; `serverPassword` flag; `configPath(s)`; `startScriptPath`; `workingDir`; `processName` (from `[game].process_name` or the exe; `.exe` stripped on Linux, L37-40); `steamCmdPath`; `installDir` with a trailing separator; `updateAppId`; `autoUpdate: false`; `windowMode`; `updateBranch`; `extra` |
| 14 | Stop | packs.js:660-665 | `[stop]`: telnet port (from a field) and save command, merged into entry |
| 15 | Install steps | packs.js:673-693; packInstall.js `runInstallSteps` (L286) | copy_if_missing (with `guard`), ini_set, line_set, web_install (stub), workshop_download (SteamCMD `+workshop_download_item`) |
| 16 | Web install | packRuntime.js:116-145 | `[install.web]` resolver (`mojangServerJar`, `terrariaServerZip`); hosts and checksum from the resolver |
| 17 | Backup and logs | packTemplate.js:163-186 | `path` or `from_property` (reads a key from a config file, e.g. `level-name`); exclude lists |
| 18 | Saved launch recipe | serverCreationService.js:655-677 | `planPack` → `entry.launch = {exe, args (quoted string), cwd, env?, fromPack: true}` (argv dropped, L667-670); `entry.stop` from `buildStop`. Skipped if `secretsPending` (L660-662) or on any error (L674-676) |
| 19 | Derived `.bat` launch (fallback) | serverCreationService.js:644-652; batchLaunch.js:325-345 | parses the written start script for non-pack games, and remains if the pack launch is not used. Not for minecraft type (L644) |
| 20 | Listing and hidden packs | packRuntime.js:156-176 `listingFromPack`; packTemplate.js:201-209 | `GET /templates` from `[ui]`; `[game].hidden` packs are loadable but not registered |

### Example A: abiotic (`games/abiotic.toml`, Windows only)
Input: name "My Server", sessionName "Cascade Crew", serverPassword "pw one", adminPassword "", maxPlayers "99", port 8950, queryPort 8952.
- Values: `maxPlayers` 99 clamped to 24 (`max = 24`, no overflow rule). Ports pass through.
- Argv (op 6, 8, 9): `-log -useperfthreads -MaxServerPlayers=24 -PORT=8950 -QueryPort=8952 -SteamServerName="Cascade Crew" -WorldSaveName=Cascade -SandboxIniPath=Config/WindowsServer/SandboxSettings.ini -ServerPassword="pw one"`. The empty admin password adds no `-AdminPassword`.
- exe `AbioticFactorServer-Win64-Shipping.exe`, cwd `AbioticFactor/Binaries/Win64` (relative to the install folder).
- Linux: no `[launch.linux]` and no shared exe, so `buildLaunch` throws. The server gets no pack launch; the log says "Pack launch not used: Game abiotic has no launch for linux." (serverCreationService.js:674-676) and keeps the derived launch.
- Config (op 10): `AbioticFactor/Saved/Config/WindowsServer/SandboxSettings.ini`, CRLF, `[SandboxSettings]` then `Key=value` lines in table order (about 40 keys).
- Entry: `sessionName` "Cascade Crew", `queryPort` true, `serverPassword` true, `configPaths` for SandboxSettings.ini and Admin.ini (`[entry]` table, not the same file as the config).

### Example B: minecraft-vanilla (`games/minecraft-vanilla.toml`, Windows and Linux)
Input: name "MC", sessionName "Hello & welcome", maxMemoryGB 8, eulaAccepted true, port 25585, install root `C:/srv/mc`.
- Web install (op 16) first: `mojangServerJar` 1.21.11, file `server.jar`, SHA-1 checked (serverCreationService.js:478-485).
- Launch, Windows: exe `java` (bare name, so planPack looks it up on PATH; if not found, the literal `java`). Args `-Xmx8G -jar C:/srv/mc\server.jar --nogui`. Linux uses `[launch.linux]`: `-Xmx8G -jar C:/srv/mc/server.jar --nogui`.
- Config (op 10): `server.properties` = `motd=Hello & welcome` (conditional on sessionName, not escaped) and `server-port=25585`, CRLF. `eula.txt` only when `eulaAccepted`: a comment line and `eula=true`.
- Warning (op 11): the stop-command warning text.
- Backup (op 17): `from_property` for the world folder (`server.properties` key `level-name`, default `world`, exclude `session.lock`); `server.properties`, `ops.json`, `whitelist.json`.
- Entry (op 13): `processName` `java.exe` (from `[game].process_name`). No `[stop]`, so no telnet fields.
- Recorded launch: `{exe: <java path or "java">, args: "-Xmx8G -jar ... --nogui", cwd: <install root>, fromPack: true}`. A PATH-resolved exe makes the recipe depend on this PC.

Other examples: arma3 (`games/arma3.toml`) uses a `lines` config with `"` quoting and CRLF, and refuses a `"` in sessionName (its pattern). Source: packs.js output of the real repo files, run read-only. Check: `maxPlayers` "0064" becomes 64 (strip rule).

### Pack-using games (grep)
- 87 `games/*.toml` files (`UNCONVERTED.md` lists terraria as the one JS game left in `games/legacy/`).
- Packs using `derive`, `compose`, or `generate`: armareforger, astroneer, atlas, avorion, dst, eco, icarus, pixark, soulmask, thefront, unturned, warfork.
- Packs with `[stop]`: empyrion, soulmask (commit aa7049e).

## 4. Implemented in Rust (`rust/crates/gp-games`) vs Node-only

| Node operation (section 3) | Rust status |
|---|---|
| Pack TOML load, `validatePack`, schema (ops 0, 20 listing) | Not implemented. gp-games parses only `games/runtime/profiles.toml` (profile.rs:162-181, `toml = "0.8"` in Cargo.toml) |
| Field cleanup, ports, derive, compose, generate, fill (1-4) | Not implemented |
| `buildLaunch`, per-OS launch, `args_if` (5-7) | Not implemented |
| argv quoting (9) | Not implemented; launch.rs holds the already-quoted `args` string |
| `planPack`, PATH resolution, exe and cwd (8) | Not implemented |
| Config file writers (10) | Not implemented |
| Warnings, entry fields, stop (11, 13, 14) | Not implemented |
| Install steps, web install, backups and logs (15-17) | Not implemented |
| `.bat` hand-launch and derived `.bat` launch (12, 19) | Not implemented |
| Saved launch recipe, consumed side (18) | Implemented: `Launch` (launch.rs:10-100) reads `exe`, `args`, `argv`, `cwd`, `env`, `files`, `priority`, `fromPack`; `problem()`, `working_dir()`, `write_script_files()` (only inside the program folder). Used by gp-process (control.rs:14) and godlyd |
| Mod sources and installers (section 1, 2) | Not implemented. No modrinth, curseforge, thunderstore, github, or workshop code in `rust/` (grep). The only trace is a test string with `curseForgeApiKey` in gp-auth/src/secrets.rs:110-117 |

Note: pack launches never set `files` (planPack has no `files`), so `write_script_files` does nothing for pack games. `files` only comes from `deriveLaunch` (batchLaunch.js:333-336).

## 5. Quirks: fix commits (`git log --oneline -n 400 -- src/server games`, 199 commits)

Commit bodies are mostly empty, so bugs are inferred from subjects and diffs.

| Commit | Bug | Guard now |
|---|---|---|
| fa476da | A pasted GitHub release-asset URL matched the repo rule and became a repo lookup | index.js:109-120: repo rule only for release pages; asset URLs fall to the direct-file rule. Test: modSources.test.js |
| 32c9512 | Modrinth pack offered when the game version was unknown; the build then failed | clientPack.js:165-170 `canMakeMrpack` requires gameVersion; routes/mods.js:195-197 |
| 278f7f2 | A dependency file already in the folder was overwritten, and a later failure deleted it | modService.js:264 `keepExisting` → `already_installed`; installer.js:87-98 skips and rolls back only that dependency. Test: modSourceInstaller.test.js |
| 2f35b1a | (feature) rollback of a failed update | modUpdates.js:160-172 restores files and lock. Test: modUpdates.test.js |
| b9265f3 | A GarrysMod zip whose only top entry is `lua/` or `materials/` was misplaced | modService.js:273-281 single-top-folder rule. Test: humanitz and garrysmod mod support |
| 3562313 | copy_if_missing refused folders; wurmunlimited | packInstall.js copy step: folders via `cp`; guard path (`insideRoot`) |
| 3571d2b | Bare commands (java) not resolved | packRuntime.js:67-83 `onPath` (same OS only) |
| ae1b03a | Pack games launched through a `.bat` | serverCreationService.js:667-670 `fromPack`; `.bat` now only the hand-launch file |
| 5e5cc4b | Start-script parse read flags after the window title wrong | batchLaunch.js parse; parity tests |
| e074753 | A password flag followed by a space (`-password bob`) leaked into logs | redact.js; test redact.test.js. UNKNOWN whether `-ServerPassword=` is masked: check redact.js |
| 2272507 | A failed SteamCMD install left an empty folder; a Conan server was created with nothing in it | success judged by SteamCMD's own closing line; retry on "Missing configuration" (serverCreationService.js, `installWithRetries`) |
| 310f9f5, 8f13b8c, 0c3cd28 | ARK RCON never came up (admin password and RCON not in the launch line) | ark-asa template sets them as launch options |
| 7f1df48 | Conan RCON port is in Game.ini; cloning rewrote neighbouring files | rconConfigRelPath; cloneRewrite.test.js |
| e96e613 | ARK maps shared one settings file | per-server copy under `GodlyPanelConfigs\<map>`, put in place before start |
| 491471c | Zip install blocked by the downloaded-file mark | unblock step before extraction (zipInstall) |

## Gaps and risks for a Rust port

- Three download policies. Mod-source downloads use guardedFetch and checksums (installer.js:36). Thunderstore uses plain fetch with a start and end host check and no checksum (modService.js:431-445). Modpack downloads use raw fetch, https only, no checksum (modpackService.js:270). Pick the guarded policy for all of them.
- DNS rebinding gap: `checkTarget` resolves the name (netGuard.js:122-124), then the request resolves it again. Pin the checked address on the connection (reqwest `resolve_to_addrs`), or accept the gap in writing.
- Redirects: the Rust default follows redirects. Use `Policy::none()` and re-check each hop, and keep the API calls on `redirect: "error"` (curseforgeClient.js:23, github.js:62).
- Thunderstore trust check is disabled by an env var (modService.js:415). Do not copy the switch; keep the stand-in in tests only.
- GitHub token has no storage path. It is read at github.js:49-52, but is not in `secretsStore` EMPTY (secretsStore.js:17-33) or the `/secrets` allowlist (settings.js:82-91). UNKNOWN whether it was meant to be set in the UI. Decide before porting.
- Permission mismatch: `mods.manage` is declared (permissionCatalog.js:20, 53) but routes are admin-only (panelRoutes.js:48). Choose one.
- Silent fallback: any `planPack` error or pending generated secret keeps the derived `.bat` launch (serverCreationService.js:660-676). The Rust port must reproduce the same fallback or the recorded launch changes without a message.
- Windows argv quoting and `.bat` rules are byte-level (packRuntime.js:37-64; packTemplate.js:94-115). Parity tests are Windows only (packsParity.test.js). Port the CommandLineToArgvW tests first.
- Machine-specific recipe: a PATH-resolved exe (`java`) becomes an absolute path (packRuntime.js:100), and `Launch::problem()` expects an existing file. A recipe copied to another PC will fail until resolved again.
- No retry, backoff or 429 handling in any provider (grep). Each source has its own size cap (5 MiB API, 512 MiB mod, 500 MB Thunderstore, 1 GiB modpack). Unify the caps and add backoff in the port.
