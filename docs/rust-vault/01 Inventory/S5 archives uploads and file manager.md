---
tags: [inventory, s5]
---
# S5 archives, uploads and file manager (Node.js GodlyPanel)

Scope: archive create/extract (util/tarZip.js, util/archiveFormats.js, zip/web/mod/modpack/self-update/SteamCMD/backup/bundle users), multipart uploads, services/fileManager.js + routes/files.js, config editing (routes/api.js config routes, util/managedFiles.js, util/safePath.js, ui/src/configParsers), services/serverBundle.js + services/bundleImport.js + bundle routes.

Read-only pass. Facts are from code read; nothing was executed. Paths are under `src/server/` unless shown otherwise. `UNKNOWN` = not read.

## Key findings

- Every archive create/list/extract goes through `util/tarZip.js`, which runs the Windows `tar.exe` (bsdtar) with `execFile`. Exceptions that use in-process `adm-zip`: file-manager zip extract and download, modpack upload, mod install declared-size pre-check, SteamCMD (Windows), client pack.
- Zip-slip defence is one name check, `unsafeEntries` (tarZip.js:133), run on the listing before extraction. Symlinks are caught after extraction in zipInstall/webInstall, and at listing time in bundle import.
- No gzip, 7z or rar code. Only SteamCMD on Linux uses `tar -xzf` (spawn).
- The file manager is confined by `resolveInside` (fileManager.js:161) on top of `rootFor` (fileManager.js:83), with Windows-specific name rules. Config saves reuse `writeManagedFile` (util/managedFiles.js:20), which checks `safePath.js` allowed roots.
- Every route in `api.js` (bundles, config, modpack, export/import), `mods.js` and `appearance.js` is admin-only. `files.js` routes are gated by `operators` plus a per-route permission (panelRoutes.js:34-52).

---

## 1. Archives

### 1a. Formats and detection

| Format | Ending | Write args (archiveFormats.js) | Level fast/balanced/max -> native |
|---|---|---|---|
| zip | `.zip` | `--format zip --options zip:compression-level=N` (:17) | 1 / 6 / 9 (:6) |
| zstd | `.tar.zst` | `--zstd --options zstd:compression-level=N` (:18) | 3 / 9 / 19 (:7) |
| xz | `.tar.xz` | `--xz --options xz:compression-level=N` (:19) | 1 / 6 / 9 (:8) |

- Write format and level come from settings (`backups.format`, `backups.level`). Unknown values fall back to zip/balanced (serverBundle.js:345-346).
- `formatForFile` (archiveFormats.js:35-41): by ending only, case-insensitive. Returns null for anything else.
- Reading does not use the ending. bsdtar auto-detects by content (tarZip.js:54-56, 84-86, 100-102).
- Writing uses `createArchive`, which passes the format explicitly so bsdtar never guesses from the name (tarZip.js:69-77).

### 1b. Tool wrapper (util/tarZip.js)

- `TAR` = `%SystemRoot%\System32\tar.exe` (:13). Hard-coded, with no Linux branch. Git's GNU tar is avoided on purpose (:10-12).
- `run()` (:16-27): `execFile`, 6 h timeout, 64 MiB `maxBuffer`, stdout as Buffer. On failure it returns `tar failed: <first 4 stderr lines>`.
- `assertPlainNames` (:32-38): refuses empty, non-string and leading `-` names (tar would read them as options, and `--use-compress-program` runs programs).
- `createZip` (:45), `createArchive` (:69-77): `-c -f out <format args> [--exclude p]... [-C dir name]...`. Whole folders are one entry each.
- `listZip` (:54), `listArchive` (:84): `-tf`. `listArchive` decodes names as windows-1252, the ANSI code page bsdtar writes on this PC.
- `listArchiveDetailed` (:100-113): names from `-tf`, type and size from `-tvf`. Line counts must match. Type is `file`, `dir` or `other` (`other` = link, device, pipe). Size is read only for the headroom check.
- `extractZip` (:60) has no check of its own. Callers list first.
- `extractArchive` (:119-126): lists, then refuses anything `unsafeEntries` flags, before extracting. Optional name subset.
- `unsafeEntries` (:133-137): after `\` to `/`, refuses a leading `/`, a drive letter `^[A-Za-z]:`, or a `..` segment.

### 1c. Consumers and their guards

| Consumer | Where | Entry cap | Size cap | Other guards |
|---|---|---|---|---|
| Game install from GitHub release | services/zipInstall.js | none | download cap = template `maxBytes`, default 1 GiB (:27, :67); `downloadVerified` limit = size + 1 MiB (downloadVerified.js:39) | asset by exact name (:73); SHA-256 must come from GitHub `digest` (:79, :108-111); host allowlist (:21, :50-57, :116); empty archive refused (:186); `unsafeEntries` (:187); **links checked after extraction** (:195); `expect` files (:197); scratch removed (:204-205) |
| Game install from maker website (zip) | services/webInstall.js | none | download default 1 GiB (:31); extras 100 MiB (:33) and pinned bytes | hosts list per template (:26, :81-88); https only, port 443 only; `unsafeEntries` (:300); link scan after extract (:306); `expect` (:312); extras must carry valid Authenticode signature (:222-225); `.msi` unpacked to scratch with `msiexec /a`, only picked files copied (:206-240) |
| Mod zip install | services/modService.js:183-217 | 20 000 (:36, :195) | declared 2 GiB (:35, :197); actual 2 GiB after extract (:215) | `assertDeclaredSizes` runs before the listing (:188-198); `unsafeEntries` (:206-208); empty refused |
| Mod download size | modSources/installer.js:17 | - | 512 MiB | `downloadVerified` `maxBytes` |
| Modpack (CurseForge) upload | services/modpackService.js:39-56, 97-118 | 50 000 (:20) | declared 8 GiB (:19), **no actual-size check** | every entry must resolve inside extract dir (:47-55); `new AdmZip(source)` loads whole file |
| File-manager zip extract | services/fileManager.js:595-686 | 5 000 (default, :595) | open file <= 1 GiB (:488, :601); declared total <= 500 MiB (:650); actual written <= 500 MiB (:675) | name must end `.zip` (:600); `entryParts` (:539-553); S_IFLNK entries refused (:625); protected destinations refused (:638); case-insensitive duplicates refused (:641-643); no overwrite (:645-646); all entries validated before writing (:616-654); rollback on failure (:682) |
| Panel self-update | services/selfUpdate.js:164 | - | - | `unsafeEntries`; app update top level must be `resources` or `update-manifest.json`; `rejectLinks` after extract (:155-162, called on stage dir) |
| SteamCMD | services/steamCmdProvisioner.js:21-41 | - | - | Linux: gzip magic, >=1024 bytes, then `tar -xzf` via spawn; chmod 0755 exe. Windows: PK magic, must contain exe name, then `extractAllTo` (**no unsafe-name check**) |
| Backups (create, recompress, restore) | services/backupService.js:370-385, 733, 770, 845 | - | - | restore lists and refuses `unsafeEntries` (~:770-772); recompress re-lists and requires manifest + >=2 names (:381-384); restore extracts one entry at a time into a `.gp-restore-<ts>` staging folder beside the target (:845) |
| Bundle export | services/serverBundle.js:353 | - | free-space check on summed sizes (:265-268) | see section 4 |
| Bundle import | services/bundleImport.js:93-152, 375-400 | 200 000 (:32, :105) | manifest 1 MiB (:32, :128); free-space check on declared sizes (:376) | see section 4 |

Other: `clientPack.js` (:215, :320) and `packShare`/`packs` write zips with `adm-zip` (UNKNOWN in detail).

### 1d. Nested single-root folders

- Only mod install flattens: a zip whose only top-level entry is one folder is that mod, and the folder name is used (modService.js:273-279). Otherwise a folder named after the zip is made.
- Game installs (zipInstall, webInstall) and modpack extract do NOT flatten. The archive is extracted whole into `installDir`.
- File-manager extract puts entries under the zip's own folder (`base` = zip's parent, fileManager.js:617).

### 1e. Permissions

- No bsdtar `-p`, `--no-same-owner` or ACL options. Extraction uses bsdtar defaults (tarZip.js:62, :125).
- adm-zip writes files with default mode (file manager, modpack, SteamCMD Windows).
- chmod 0755 only for the SteamCMD exe on Linux (steamCmdProvisioner.js:~34).

### 1f. Progress reporting

- zipInstall/webInstall: `log()` lines plus `onStage("downloading" | "installing")`. Download log every 10% (zipInstall.js:173-179; webInstall.js:282-288).
- Bundle export phases: `measuring`, `copying`, `archiving`, `done` (serverBundle.js:226, :274, :351, :358). Export jobs announce them (exportJobs.js:111).
- Bundle import phases: `checking`, `extracting`, `registering`, `done` (bundleImport.js:338, :399, :453, :527). Stored on job by importJobs.js:87-88.
- Backups: `progress(server, phase)` (backupService.js ~:745-770).
- No progress for mod install, modpack, file-manager zip or tar itself.

### 1g. Temp locations

- `os.tmpdir()` prefixes: `ghp-dl-` (fileManager.js:710, download zip), `godlypanel-export-` and `godlypanel-bundle-` (serverBundle.js:258, :275), `godlypanel-import-` (bundleImport.js:132), `gp-mod-` (modService.js:202), `gp-modsrc-` (modSources/installer.js), `gp-restore-read-` (backupService.js:720).
- Inside the server: `<installDir>\.godlypanel-download\` for zip and web downloads, removed in `finally` (zipInstall.js:151, :204-205; webInstall.js:258, :319-321). A `extra\` subfolder for msi extras.

---

## 2. Uploads

All multipart uploads use `multer` (v2.5.0), `diskStorage` except appearance. Errors go through `middleware/uploadErrors.js:12-26`: `LIMIT_FILE_SIZE` -> 413 `That file is too large - the limit is <label>.`; `LIMIT_UNEXPECTED_FILE` -> 400 `Send the file as "<field>"`; others -> 400 with `err.message`.

| Route | Auth | Field | Limit | Temp dir (filename) | Cleanup |
|---|---|---|---|---|---|
| `POST /api/server/:serverName/files/upload?dir=` (routes/files.js:195) | `operators` + `files.edit`; launcher names admin-only | `file` | 100 MiB (files.js:39, :91) | `uploadsDir\file-manager\` (`<24 hex>.upload`, files.js:81-92) | removed in `finally` before the reply (:196-203) |
| `POST /api/uploads/bundle` (routes/api.js:392) | admin | `bundleFile` | 20 GiB (api.js:355-365) | `uploadsDir\incoming-bundles\` (`<ms>-<rand>.part`) | moved into `uploadsDir\bundles\<uuid>.gpserver` by `stageUpload` (bundleUploads.js:21-40); temp removed on failure |
| `POST /api/uploads/modpack` (routes/api.js:523) | admin | `modpackZip` | 500 MiB (api.js:508-515) | `uploadsDir\incoming\` (`<ms>-<rand>.upload`) | removed before reply (api.js:530-531); kept copy under `uploadsDir\modpack-<ms>-<8hex>\` |
| `POST /api/server/:serverName/mods/upload` (routes/mods.js:86) | admin | `mod` | 500 MiB (mods.js:44-52) | `uploadsDir\mods\` (`<ms>-<rand>.upload`) | `fs.rm` after reply (:88-90) |
| `POST /api/appearance/:type/image` (routes/appearance.js:112) | admin | `image` | 12 MiB | **memoryStorage** (appearance.js:21-25) | none (in memory) |

- No chunked, resumable or Content-Range upload anywhere (grep).
- Bundle staging: `sweepStaleUploads` runs on every stage and plan; drops `.gpserver` files older than 1 h (bundleUploads.js:13, :60-68).
- Modpack/incoming: `cleanupStaleUploads` (modpackService.js:147-165) runs on a timer `upload-sweep` (index.js:119-122; default `polling.uploadSweepMs` 3 600 000, configSchema.js:55). It removes `incoming\*` older than 1 h, and `modpack-*` folders whose `original.zip` is older than 24 h (modpackService.js:34).
- Mod uploads: `installUpload` -> `installIntoFolder` (modService.js:252-284). Non-zip files must have an accepted extension and are copied; zips are unpacked (section 1c).
- Filename checks: file manager refuses separators, `.`, `..`, empty names (fileManager.js:500-503). Bundle upload keeps no original name (bundleUploads.js:24). Modpack upload keeps no original name in path.

---

## 3. File manager

### 3a. Routes (routes/files.js; mounted under `operators`, panelRoutes.js:45)

All paths start `/api/server/:serverName`. `:serverName` resolves the server (files.js:32-37, 404 if unknown). `failure()` (files.js:69-73): a `FileError` gives its own status and code; any other error is logged by code only and answered `That file operation failed.` (500).

| Method + path | Permission | Request | Success response | Notes |
|---|---|---|---|---|
| GET `/files/list?path=` (:96) | files.view | query `path` (default "") | `{path, entries:[{name,path,type,size,modifiedAt,protected}], truncated}` | folders first, then names, both case-insensitive (fileManager.js:248-263); cap 5 000 (:57, :265); type `file`/`dir`/`link`/`other` |
| GET `/files/read?path=` (:106) | files.view | `path` | `{content, size, modifiedAt}` | text only, see 3c |
| GET `/files/download?path=` (:117) | files.view | `path` | file as attachment, or folder as `<name>.zip` | folder zipped by AdmZip in memory; temp removed after send (:126-132) |
| PUT `/files/write` (:137) | files.edit | JSON `{path, content}` | `{success, size, modifiedAt}` | launcher names admin-only (:141); logs `files.saved` |
| POST `/files/mkdir` (:151) | files.edit | JSON `{path}` | `{success}` | non-recursive; parent must exist (fileManager.js:317-330) |
| POST `/files/rename` (:164) | files.edit | JSON `{from, to}` | `{success}` | launcher check on `to` only (:168); case-only rename allowed for same inode (fileManager.js:341-346) |
| POST `/files/upload?dir=` (:195) | files.edit | multipart `file` | `{success, path, size}` | section 2; launcher names admin-only (:185) |
| POST `/files/extract` (:207) | files.edit + **admin only** (:210) | JSON `{path}` | `{success, files, folders}` | refused 403 `forbidden` for non-admin |
| POST `/files/delete` (:222) | files.delete | JSON `{path}` | `{success, trashId}` | moves to trash, not delete |
| GET `/files/trash` (:234) | files.delete | - | `{items:[{id, originalPath, deletedAt, type}]}` | newest first |
| POST `/files/trash/restore` (:242) | files.delete | JSON `{id}` | `{success, path}` | id must match `^\d{13}-[0-9a-f]{6}$` |
| POST `/files/trash/purge` (:254) | files.delete | - | `{success, removed}` | empties all items (olderThanMs 0) |

Refusal codes and statuses (fileManager.js:23-40): `outside` 400, `no_folder` 404, `not_found` 404, `exists` 409, `protected` 403, `binary` 415, `too_big` 413, `not_a_file` 400, `not_a_dir` 400, `bad_path` 400, `parent_missing` 409, `bad_trash_id` 400, `too_many` 413, `unsafe_archive` 400, `not_a_zip` 415, `empty_name` 400. Route-level codes: `bad_input` 400, `restricted_type` 403, `forbidden` 403. Route-level `requirePermission` adds `forbidden_server` 403 and `unauthenticated` 401 (middleware/permissions.js:79-89).

### 3b. Path rules (fileManager.js)

- `rootFor(server)` (:83-110): server folder must be an existing directory. Refused (`outside`) if it equals, sits inside, or holds the panel data folder, compared both as written and by `realpath`.
- `splitRel` (:118-141):
  - max 1 024 chars (:55, :119); NUL refused.
  - lone `/` or `\` = folder itself (:123).
  - leading `/` or `\`, or **any colon**, refused as `outside` (:125). This blocks drive letters, UNC and alternate data streams.
  - split on `/` or `\`; one trailing empty segment is dropped (:127-129).
  - a leading `.` is harmless; `.`, `..` or empty elsewhere refused (:135-136).
- `checkSegment` (:145-154):
  - max 255 chars (:56).
  - no trailing `.` or space.
  - no `<>"|?*` (:65).
  - no control chars (< 32).
  - no Windows device name on the part before the first dot: `CON PRN AUX NUL COM1-9 LPT1-9`, case-insensitive (:64).
- `resolveInside` (:161-175): walks each existing part with `lstat`. A symlink (and junction, which Node reports as a symlink) is refused as `outside` (:170). Missing parts end the walk. Final `isWithinFolder` check (:173).
- Case: `keyOf` lowercases for comparisons (:70). `isWithinFolder` compares whole segments (:76-80). Duplicate zip entries are refused case-insensitively (fileManager.js:641).
- Hard links are not detected (lstat only).
- Protected (`isProtected`, :181-187): any path part equal to `.godlypanel-trash` (case-insensitive), last part `.godlypanel-server.json`, or any name ending `.bak`. Protected items can be read and listed, but not written, made, renamed (either side), deleted, uploaded over, extracted into, or restored over.

### 3c. Editable-file rules

- `readText` (:281-291): must be a file; size <= 2 MiB (`MAX_READ`, :59); binary if the first 8 KiB (`SNIFF_BYTES`, :58) contain a NUL byte (`looksBinary`, :237-246); read as UTF-8.
- `writeText` (:293-315): text <= 2 MiB (`MAX_WRITE`, :60); protected refused; parent must exist; existing target must be a file and not binary. Save goes through `writeManagedFile` (managedFiles.js:20-32): copy to `.bak`, write to `<file>.<pid>.tmp` then rename, falling back to direct write on EPERM/EBUSY/EACCES/EXDEV (:39-49), then `recordVersion` (configHistory, 60 versions per file, 2 MiB per file, 40 MiB total, configHistory.js:16-18).
- No extension allow-list for reading or writing. Only the NUL-byte sniff and the launcher list apply.
- Launcher names (routes/files.js:43-54, `isLauncherName`): last path part, trailing dots and spaces trimmed, lower-cased, extension in `.bat .cmd .ps1 .vbs .vbe .js .jse .wsf .exe .com .scr .msi .lnk .dll`. Blocks non-admin write, mkdir, rename-to and upload (:141, :154, :168, :185). `.jar` is deliberately not listed.
- Non-admin can still read, download, and rename a launcher away (`from` is not checked).

### 3d. Trash

- Layout: `<server>\.godlypanel-trash\<ms13>-<hex6>\data\<original path>` and `meta.json` = `{originalPath, deletedAt, type}` (fileManager.js:374-395). The record is written before the move, and a half-made folder is removed.
- `restoreFromTrash` (:434-454) re-checks `originalPath` with `splitRel` and `isProtected`, refuses an existing target, and makes missing parent folders.
- `purgeTrash` (:460-483) defaults to one week (`WEEK_MS`, :61). **Only caller is the purge route with age 0** (files.js:257). Nothing expires trash automatically.
- Trash is skipped when listing for download (fileManager.js:740).

### 3e. Downloads

- File: sent as is (`prepareDownload`, :692-697).
- Folder or server root: `gatherTree` (:738-754) walks it, skipping trash and links. Limits: 20 000 items (`MAX_DOWNLOAD_ENTRIES`, :489, :745), 200 MiB total of file sizes (:692, :705). Zipped by AdmZip into `os.tmpdir()\ghp-dl-*` (:710-729). Each file is re-checked with `lstat` before read (:722-724). Zip name is `<folder>.zip`, or `<server>.zip` for the root.

---

## 4. Config editors and server bundles

### 4a. Config editor (routes/api.js, admin-only: `/api` is mounted under `requireRole("admin")`, panelRoutes.js:52; reads are admin-only by design, panelRoutes.js:26)

- `GET /api/config/:serverName?file=` (api.js:473-483) -> `{content}`. BOM stripped.
- `POST /api/config/:serverName` body `{fileName, content}` (api.js:486-505) -> `{success, message}`. `content` must be a string. A BOM is kept if the file had one (api.js:467-471, :497).
- `configPathFor` (api.js:74-79): `LAUNCH_OPTIONS_FILE` maps to the start script (game-type dependent, api.js:64). Otherwise own-key lookup in `server.configPaths` (`Object.hasOwn`, so `constructor` is not a file). Falls back to `server.configPath`.
- Save goes through `writeManagedFile` (section 3c). The file must be inside `allowedRoots()` (safePath.js:18-31): `serversRoot` plus every server's `installDir` and `workingDir`, lower-cased. `assertWithinAllowedRoots` throws `path_not_allowed` (safePath.js:43-52). The `.bak` is checked before it is written.
- No syntax validation on the server. Only type checks.
- Launch script editing also exists: `PUT /api/server/:name/launch` (serverWindowRoutes.js:62). UNKNOWN in detail.

### 4b. Formats (UI side only; the server stores raw text)

Parser per file is set in `ui/src/configCatalog.js` (`parser:` fields, :797-1010):

| Parser | File | Read/write rule |
|---|---|---|
| `ini` | ui/src/configParsers/ini.js (-> lineKV, sectioned) | `[section]` + `key=value` (lineKV.js:9-98) |
| `properties` | properties.js (-> lineKV, unsectioned) | `key=value` |
| `json` | json.js:11-94 | `JSON.parse`, flatten to dotted paths, write `JSON.stringify(root, null, 2)` |
| `xml` | xmlProperties.js:9-81 | regex `<property name="" value="">`; decodes 5 entities |
| `convar` | convarCfg.js:8-61 | `//` or `#` comments; quotes kept if they were there |
| `palworld` | palworldStruct.js:8-72 | UE struct text |
| `launchArgs` | launchArgs.js | Windows cmd-style tokens; `OPERATOR` redirect/pipe guard (:13) |
| `valheimLaunch` | valheimLaunch.js:9-132 | known flags; ALWAYS_QUOTED names (:30) |

### 4c. Bundle export (`.gpserver`, serverBundle.js)

- Route: `POST /api/server/:name/export` (api.js:320) -> 202 job. Job poll and one-time download: `/api/export-jobs/:id` and `/download` (api.js:334-348). Admin only.
- Body: `include` `saves` (default) or `all`; `secrets` boolean, default false (api.js:322-324; serverBundle.js:202-203).
- Refusals: shared install (:208-212); removal plan not a folder-owned server (:213-216); server not fully stopped, 409 (:217-219); `saves` for a game with no `updateAppId` (:221-223).
- Contents:
  - `saves`: folders from `backupSpecsFor` (with their excludes), plus the mods folder (:116-140).
  - `all`: the whole install folder (:116-117).
  - Named files: `startScriptPath`, `configPath`, `configPaths`, plus small "neighbour" text files (:144-155).
- Excluded: symlinks (:324); control names `.godlypanel-server.json` (MARKER_FILE) and `.godlypanel-bundle.json` (:38, :326); any `specExcludes` (:327); files the record names are carried from a staged copy, not the original (:333).
- **Not excluded** (code read): `.godlypanel-trash` and `*.bak` inside a folder that goes in whole (`all` mode, or a saves folder that contains them).
- Secrets (serverBundle.js:41, :172-183, :250):
  - Keys matching `/pass(word)?|secret|token|api.?key/i` in the record and options become `{{secret:<key>}}` unless `secrets` is true.
  - Exact secret values are replaced in staged text files only (:250, :285).
  - Staged text files: under 1 MiB (`TEXT_LIMIT`, :46, :280) and no NUL byte (:282). Other named files are archived as they are, with their secrets.
- Path rebasing: install folder -> `{{serverRoot}}` (:39, :236-238). Name -> `{{serverName}}` (:243). Machine paths of this PC are dropped and listed under `dropped` (:45, :72-93). A web address is kept (fix bb25afd).
- Manifest `.godlypanel-bundle.json` (:289-307): `version` 1 (:34), `panelVersion`, `sourceName`, `createdAt`, `game`, `include`, `secretsIncluded`, `server` (record), `ports`, `options`, `autoUpdate`, `schedules` (other-server schedules omitted and counted), `modLock`, `omitted`, `dropped`, `secretFields`.
- Archive: `createArchive` in the backup format (:345-353). File name `<slug>-YYYYMMDD.gpserver` (:348). Written to `.partial`, then renamed.
- Free-space check on summed sizes before staging (:263-268).

### 4d. Bundle import (`bundleImport.js`)

- Upload: `POST /api/uploads/bundle` (api.js:392) -> `{uploadId}`. Plan and import take exactly one of `uploadId` or an absolute local `path`. A `\\` or `//` path is refused (api.js ~:385-389 via `bundleSource`). A path bundle is never deleted.
- `POST /api/import/plan` (api.js:402) -> plan, no extraction except the manifest. `POST /api/import` (api.js:414) -> 202 job. `GET /api/import-jobs/:id` (api.js:434). Admin only.
- The new server always goes in the panel's servers folder. The request cannot pick a folder (api.js:412-413; bundleImport.js:360-365 applies only to internal callers).
- `readBundle` (bundleImport.js:93-152):
  - name must end `.gpserver` (case-insensitive, :95). Content type is detected by bsdtar, so zip, zstd and xz are all accepted.
  - entry cap 200 000 (:105).
  - any `other` entry (link, device, pipe) refused (:108).
  - `unsafeEntries` (:111-112).
  - `unsafeName` (:84-88, :116): `:<>"|?*` or control chars, trailing `.` or space, reserved device name.
  - case-insensitive duplicates refused (:118-120).
  - exactly one root `.godlypanel-bundle.json` as a file, <= 1 MiB (:123-130).
  - manifest read through `extractArchive(abs, tmp, [manifest])` (:135).
- `validateManifest` (:155-178):
  - `version` integer >= 1; > 1 refused as `newer_bundle`.
  - every string <= 4 096 chars (`MAX_STRING`, :34).
  - `game` must be a known template.
  - `include` `saves` or `all`.
  - record `type` and `updateAppId` must map to the same game.
  - `ports` integers 1-65535.
  - `options` object; `schedules` <= 50 plain objects; `modLock` array <= 5 000; `secretFields` strings.
- Import (`importServer`, :329-535):
  - refuses shared-install games (:341-343) and taken names (:347).
  - ports checked with `validateNewServer`; falls back to suggestions (:198-228).
  - folder `slugify(name)` under the servers root; must not exist (:368-373).
  - free-space check on declared sizes (:376).
  - `extractArchive(abs, dest)` (:400), then remove the manifest, then `assertNoLinks` (:401-402, :275-283).
  - record rebuilt from the manifest. `id`, `createdAt`, `source`, `autoUpdate`, `steamCmdPath`, `name`, `installDir` dropped (:421). Tokens filled (`fillText` :411-417). Every string must stay in the new folder (`anyStringLeaves`, `leavesFolder`: no `{{`, no `\\` or `//`, no `..`, no drive path outside dest; :53-67, :423).
  - `{{secret:key}}` -> new random password per key (`randomPassword`, :407-415). Listed in warnings.
  - named files must be inside dest (:441-443). Neighbour text files get tokens and the old quoted name rewritten (:445-451).
  - `cleanOptions` (:287-322): only known scalar keys, `autoStart` forced to false, backup paths kept only if full paths inside the new folder.
  - schedules: `validateTask` each; invalid ones skipped with a warning (:496-509).
  - mod lock: `modLock.add` per entry; `TypeError` skips (:484-493).
  - `saves` bundle: game download starts in background if SteamCMD is installed, else a warning (:511-523).
- Failure: an undo list runs in reverse (:381-383, :529-531): folder, registration, options, auto-update setting, mod lock file, schedules, parent folder if created.
- Warnings (`warningsFor`, :231-245): generated passwords, dropped settings, omitted schedules, major.minor panel version mismatch.

---

## 5. Tests (tests/)

Archive and install, unit:
- `unit/archiveFormats.test.js` - format by ending (ignore case); split stem; levels and options; leading-dash names refused; round trip zip/zstd/xz; `../` entry refused and nothing extracted (Windows only).
- `unit/tarNames.test.js` - names passed to tar never start with `-`.
- `unit/zipInstall.test.js` - asset picked by exact name; checksum from `digest` only; spec checked; GitHub host allowlist; draft/prerelease, missing file, no checksum, size cap, non-GitHub URL refused; checksum mismatch deletes file; redirect to non-GitHub host refused; download larger than declared stopped; `..` entry refused before unpack; empty archive and missing `expect` refused.
- `unit/webInstall.test.js` - host allowlist; spec defaults; lookup refusals (address, size cap, bad checksum); single file install and checksum mismatch; redirect off-list refused; zip with `..` unpacks nothing; extras: pinned hash, pinned size, signature, `msi` link, folder-in-folder; Mojang and Terraria specifics.
- `unit/modArchiveLimits.test.js` - ordinary archive ok; >2 GiB declared refused; >20 000 entries refused; `..` and absolute entry refused; non-zip refused; temp folder empty after refusal.
- `unit/modpackSafety.test.js` - modpack ids and uploads kept under own ids; no write outside folder, not a modpack, or bomb leaves nothing; CurseForge file names only.
- `unit/downloadVerified.test.js` - sha512 match/mismatch; sha256 fallback; `maxBytes` stop deletes partial; unlimited if not given.
- `unit/tarNames.test.js` (dup listed above).

Bundles, unit:
- `unit/serverBundle.test.js` - saves vs all contents; default folder; no PC path in manifest or files; dropped paths listed; web address kept; secrets off (password absent from archive, token stands in) vs on; schedules and mod lock; refusals (include/secrets values, not owned, unknown game, shared install, no update app id, running 409); disk full 507 and no archive; failure leaves no partial.
- `unit/bundleImport.test.js` - list types for zip and zstd; link and hard link marked `other`; plan reads manifest only; warnings; round trip (files byte-identical, rebased, mod lock, schedule, options, auto-update); saves-only and SteamCMD; secrets regenerated or kept; name taken in any case; never removes existing folder; ports; hostile bundles (`..`, drive letter, mid `..`, symlink, hard link, case dup, colon, trailing dot, device name, too many entries, manifest >1 MiB, newer manifest, unknown game, record path outside, UNC record, token unfilled, non-JSON manifest, no manifest, disk full); failure part way removes everything.
- `unit/bundleUploads.test.js` - stage moves file under UUID; non-UUID refused; discard; sweep only old `.gpserver`.

File manager, unit:
- `unit/fileManager.test.js` - HOSTILE corpus (18 paths: `..`, `..\x`, `a/../../x`, `/etc/x`, UNC, `C:\x`, `x:stream`, `a:b`, `CON`, `nul.txt`, `com1`, `a.`, `a `, `a<b`, `a//b`, 300 chars, `a/./b`) refused by stat/list/read/write/mkdir with nothing created; bad types and length; dot file and spaces OK; sibling prefix not inside; data-folder refusal incl. junction; link listed as link and not read; list order and cap 5 000; read size, binary, folder; write keeps `.bak` and history, binary refused, 2 MiB cap, protected write refused but read ok; mkdir, rename (refuses overwrite and folder into itself), trash and restore byte for byte, restore onto existing refused, bad record path refused, damaged record skipped, purge with age 0 and week limit; saveUpload never deletes source, hostile names, protected names, size, link source, junction; extractZipHere: normal, hostile name (nothing written), symlink entry, existing file, protected name, >5 000 entries, declared total, rollback, not a zip, junction; prepareDownload: file as is, folder zip without trash or links, cleanup, size cap, root zip.
- `unit/properties.paths.test.js` (property tests, `tests/helpers/fc.js`) - inside-folder rule over generated paths; sibling prefix; climb-out; case and slash; other drive; `..` in any position always flagged; absolute (rooted, drive, UNC) always flagged; `unsafeEntries` keeps offenders in order.
- `unit/properties.safety.test.js` - PNG/JPEG sniff (any header size; refuses text claiming to be an image); line diff exact and shortest; start-script reader refuses chained or redirected lines.
- `unit/configSchema.test.js` - not read (panel config, not game files).
- `unit/readJson.test.js` - not read.

Config and parsers:
- `ui/src/__tests__/launchArgs.test.js` - launch-args parser (UI).
- `unit/properties.parsing.test.js` - launch options and property helpers (server util, not file editor).
- `unit/lineKV`, `ini`, `json`, `xml`, `convar` - no test file found in tests/ or ui/src/__tests__.

API, integration:
- `api/files.test.js` - list empty; write and `.bak` on rewrite; mkdir and move; upload content unchanged and temp removed; duplicate name 409; no file 400; admin zip extract; trash cycle; download file and folder zip, temp removed; hostile paths refused and nothing created; generic 500 message; viewer 403 on change, reads ok; editor can change but not delete or read trash; per-server limit 403 `forbidden_server`; no sign-in 401; launcher files admin-only; launcher names by extension.
- `api/importBundle.test.js` - admin only on all routes; bad source or form refused; unknown job 404; upload 404; export -> upload -> plan -> import under new name; import from path leaves file; text renamed `.gpserver` refused at plan.
- `api/exportBundle.test.js` - admin only; bad wrong-type values refused; unknown job 404; background export and single download; running server fails job, nothing left; activity log has no path.
- `api/uploadsAndLimits.test.js` - modpack zip accepted and copy removed; non-modpack refused and nothing left; upload id that is a path not followed; backup keep count >= 1; config file named like an object key treated as no file; `__proto__` in settings ignored.
- `api/mods.test.js` (lines ~239-278) - `.jar` upload ok; `notes.txt`, `..jar`, `bad name!.jar`, wrong field refused 400; zip with wrapper folder and loose zip ok.
- `api/zipInstall.test.js` - 409 with details until agreed; non-true = no; GitHub unreachable still asks; no-checksum refused; ports checked first; install after agreement (Windows).
- `api/webInstall.test.js` - 409 with details; extras question; checksum-missing wording; install after agreement (Windows).
- `api/configBom.test.js` - BOM not sent to form; kept on save; not added where absent.

Harness: `tests/helpers/fc.js` wraps fast-check (dev dependency), seed fixed in CI. `tests/fixtures/web-install-golden.json` pins web install outputs (UNKNOWN in detail). Windows-only suites use `windowsOnly` or `onWindows` skips.

Security/traversal corpus: the `HOSTILE` list in `unit/fileManager.test.js:41-59`, the per-format `../` archives in `unit/archiveFormats.test.js:146`, the hostile-bundle block in `unit/bundleImport.test.js:463-517`, and the property tests in `unit/properties.paths.test.js`.

---

## 6. Fix commits touching archives, uploads, file manager, paths, bundles (git log -n 400 -- src/server)

| Commit | Bug / change | Guard now in code |
|---|---|---|
| 312f3da | import accepted network paths; staged bundle could be swept mid-import; import logged twice | `//` and `\\` refused (api.js ~:385-389); `touch` of staged file (api.js:420); `log once` |
| 914f7ed | names read from verbose listing, which owner fields can fake; long space run made regex slow; `//` record paths; backup folder outside new folder | names from `-tf` only; verbose regex bounded (tarZip.js:91, :100-113); `leavesFolder` and `isInside` (bundleImport.js:53-59, :310) |
| bb25afd | web address in record treated as machine path | `MACHINE_PATH` needs a drive letter not part of a word (serverBundle.js:45) |
| ee346c8 | server folder that is a link into data folder was browsable | `rootFor` checks path and realpath (fileManager.js:93-108) |
| 0f3aa98 | config and launch scripts written to any absolute path in the record | `safePath.js` allowed roots (:13-52), used by `writeManagedFile` |
| 839b443 | unknown stored backup format or level crashed | fallback to zip/balanced (serverBundle.js:345-346; backup code similar) |
| 4c2a2ba | refused backup under size limit removed other files | UNKNOWN in detail (backupService) |
| 2c14768 | settings prototype pollution; scoped live events; backup retention floor; more | `Object.hasOwn` in configPathFor (api.js:76-77); `__proto__` filtered (bundleImport.js:76); tests `uploadsAndLimits`, `scopedAccess` |
| 278f7f2 | mod install could delete a plain file a dependency only overwrote | `skipInstalled` leaves existing plain file in place (modService / modSources) |
| b9265f3 | a zip with only `lua/` or `materials/` at top level | modService flatten rule (modService.js:273-279); note in garrysmod source |
| 7f1df48 | clone left neighbouring config files with old names | `withNeighbours` and `rewriteStrings` (cloneService; reused by bundle, serverBundle.js:20, bundleImport.js:23) |
| fa476da | pasted GitHub release asset was treated as a page, not a file | direct file link (modSources) |
| 9571a4d | feature: file manager upload, zip extract, download | (feat, not a fix; this is the file manager's birth) |

Commit lines are in `git log --oneline -n 400 -- src/server`. Unrelated hits (`491471c` "unblock-the-zip install step") are README and smoke-test changes, not code guards.

---

## 7. External tools and packages

- Windows `C:\Windows\System32\tar.exe` (bsdtar): create zip, zstd, xz; list; extract (tarZip.js:13, :47-125). Used by backups, bundles, zip install, mod zip install, self-update.
- Windows `msiexec /a` (webInstall.js:64) - admin image of `.msi` extras.
- PowerShell `Get-AuthenticodeSignature` (webInstall.js:49-51) - signature check of extras.
- Linux `tar -xzf` via `spawn` (steamCmdProvisioner.js:29) - SteamCMD tgz.
- npm `adm-zip` ^0.6.1 (package.json) - in-process zip read and write: fileManager.js, modpackService.js, modService.js, clientPack.js, steamCmdProvisioner.js (Windows).
- npm `multer` ^2.5.0 - multipart: routes/files.js, api.js, mods.js, appearance.js.
- npm `express` ^4.18.2 - `express.json()` default 100 KB limit (app.js:104) applies to file writes and config saves; 413 from body-parser (error handler app.js:158-166).
- npm `smol-toml` ^1.6.0 - TOML, in games/packs (not archive; noted for completeness).
- npm `fast-check` ^4.10.2 - dev dependency for property tests (tests/helpers/fc.js).
- Node built-ins: `node:fs`, `node:stream/promises` (downloadVerified.js:5-6), `node:crypto`, `node:child_process`, global `fetch` (undici), `AbortSignal.timeout`, `TextDecoder("windows-1252")`.
- Not used: yauzl, unzipper, archiver, node-tar, node-7z, unrar, zlib gzip/gunzip, any 7z or rar tool.

---

## Gaps and risks for a Rust port

- bsdtar is the only archive engine and it is hard-coded to `System32\tar.exe` (tarZip.js:13). Rust needs its own zip, tar, zstd and xz code or a crate. It must read names as windows-1252 for old archives (tarZip.js:84-86) and write zip64 with UTF-8 names.
- No uncompressed-size or compression-ratio guard in zipInstall, webInstall, bundle import, backup restore or modpack. Declared sizes from zip headers can be forged (modpackService.js:43-46 notes this). Bundle import headroom uses declared sizes (bundleImport.js:376).
- Symlinks in game zips are caught only after extraction (zipInstall.js:195; webInstall.js:306). On a refusal the extracted files stay in installDir (only the scratch folder is removed). Rust should check every entry before writing and create files with no-follow.
- `downloadVerified` uses `fetch` with redirect follow, then checks the final URL (downloadVerified.js:32-34). The off-list host gets the request before the check. Rust should follow redirects manually and check each hop.
- Secret scrubbing in bundle export covers only small, non-binary named or neighbour text files (serverBundle.js:273-287). Other files in archived folders are copied verbatim, even with `secrets` off. `all` mode also takes `.godlypanel-trash` and `.bak` files (code read; not tested).
- Trash never expires: `purgeTrash` default one week (fileManager.js:61, :460) has no scheduled caller (only files.js:257 with age 0). Decide whether Rust should add retention.
- Hard links are not detected in the file manager (`lstat` shows symlinks and junctions only, fileManager.js:170). Rust on Windows should also check reparse points and hard-link counts.
- The launcher-extension list is closed and Windows-centric (files.js:43). It lacks `.hta .pif .cpl .reg .url .inf`, and says nothing about Linux `.sh` or the executable bit, which matter once the server runs on Linux.
- Case rules are Windows-only (fileManager.js:70, :641 lowercase everything). On Linux they would wrongly refuse distinct names such as `A.txt` and `a.txt`. Rust needs per-platform rules.
- Size limits are inconsistent: 100 MiB file manager, 500 MiB mods and modpack, 20 GiB bundles, 2 MiB read and write, 100 KB JSON body (app.js:104). Multer uses disk for most and memory for appearance. adm-zip loads whole archives into memory (fileManager.js:607, modpackService.js:40, modService.js:191), so a 1 GiB open limit means 1 GiB of RAM. Rust should stream to disk with the same caps.
