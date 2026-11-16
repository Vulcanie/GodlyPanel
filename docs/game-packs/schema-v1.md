# Game pack schema v1

A pack is one TOML file, `games/<id>.toml`. The loader and validator are `src/server/games/packs.js` (the source of truth; if this page and the validator disagree, the validator wins). `games/abiotic.toml` is the reference example.

`docs/game-packs/pack-schema-v1.json` is the same contract as JSON Schema (draft-07) for editors and other implementations such as the Rust daemon. It covers structure only; rules that look across the pack (a `{placeholder}` or `when` naming a declared key, `workshop_download.ids` naming an ids field, regexes compiling) stay in the validator. `tests/unit/packSchema.test.js` checks every shipped pack against it.

All paths are relative to the install folder (install dir plus `install.layout_root`), use forward slashes, and never contain `..`.

## Tables

- `schema = 1` (required).
- `[game]`: `id` (lowercase, digits, dashes; same as the old JS file name), `name`, `type`, `method` (all required).
- `[install]`: `steam_app_id`, `store_app_id`, `shared`, `layout_root` (mirrors the old `updateAppId`, `storeAppId`, `sharedInstall`, `installLayoutRoot`).
- `[[field]]`: `key`, `label`, `type` = `text | password | int | bool | enum | ids`. Optional: `default`, `default_from` (another key used when the value is empty), `min`, `max` (int: below min gives `default`, above max gives max, non-numbers give `default`; with `overflow = "default"` above max also gives `default`, matching the old `wholeNumber`), `values` (enum), `choices` (list of suggested strings for the UI; not enforced), `required` (empty after defaults throws), `max_len`, `pattern` (regex tested on the trimmed value; a mismatch throws, as the old `cfgText` did). Text values are trimmed. `strip` (text only): a regex; every match is removed and whitespace is collapsed, applied before `pattern` and `max_len`. Use it where the old definition silently cleaned a value instead of rejecting it.
- `[[derive]]`: `key`, `from`, `add`: a computed port or number, `values[key] = values[from] + add`, usable in templates.
- `[[port]]`: `key`, `label`, `default`, `proto` = `udp | tcp`.
- `[launch]`: `cwd` (relative to the install folder), `exe` (relative to `cwd`; or `[launch.windows]` / `[launch.linux]` with their own `exe`, optional `args`, `args_if`, `env`), `args` (list; each entry is a template string that becomes exactly one argv element, or an inline `{ when = "<key>", arg = ... }` / `{ unless = ... }` that keeps its position in the order), `args_if` (list of `{ when = "<key>", arg = "<template>" }` or `{ unless = ... }`, appended at the end; `arg` may also be a list of templates, giving several argv elements, e.g. `["+sv_setsteamaccount", "{gslt}"]`; `when` appends only when the value is non-empty, non-zero, not false; `unless` is the opposite), `[launch.env]` (templates).
- `[[config_file]]` (any number): `kind = "lines"` writes `lines`, a list of templates or `{ text, when | unless }` (Source `.cfg`, plain text); `kind = "ini"` has `path`, `section`, `[config_file.defaults]` (ordered `Key = "value"` strings, templates allowed), optional `eol = "lf"` (default CRLF). Written when a server is created. Both kinds end with a trailing empty line.
- `[[backup]]`: `path`, `label` (or `from_property = { file, key, default, suffix? }` instead of `path`: the folder name is read from a key in a file the game writes, e.g. Minecraft `level-name`). `[[log]]`: `kind = "dir" | "file"`, `path`, `label`.

## Templates

`{key}` is replaced by a field, port, or built-in value (`name`, `installDir`, `steamCmdExe`, `slug`). `{{` and `}}` are literal braces. There is no shell: the result is an argv array, so quotes, spaces and `%` in a value need no escaping and cannot change what runs. Control characters are stripped from text and password values.

## Extensions (added after the first 56 packs)

- **Field type `ids`**: a list of Steam Workshop ids. Input is bare numbers or workshop links (`?id=123`), split on commas, whitespace or `;`; duplicates dropped; anything else throws. `max_items` caps the count. The value is the canonical comma string `"12,34"`.
- **Field `replace`**: `{ pattern, with }` or a list of them, applied after `strip` (e.g. spaces to `_`). **`generate = N`**: when the value is still empty after defaults, fill it with N random letters and digits (stored once at creation, not on every launch).
- **Filters**: `{key|json}` and `{key|xml}` escape the value for JSON strings or XML text/attributes. Chain with more `|`.
- **Conditions**: wherever `when` / `unless` appear (inline args, `args_if`, config files, lines, warnings, compose, install steps) each may be one key or a list. All `when` keys must be set and all `unless` keys unset (an AND).
- **`[[compose]]`**: `{ key, when|unless, text }` builds a value from a template when its condition holds, else the empty string. Use it for a conditional segment inside one argv element: `"-cfg={cfg}{extra}"`. Evaluated after `[[derive]]`, in file order.
- **`[[config_file]]`** also takes `when` / `unless` (skip the file), `final_newline = false` (no trailing empty line), and in `lines` an entry `{ each = "<ids key>", text = "... {item} ...", sep = "" }`: one line per id, or with `sep` one line joining them.
- **`[game]`** may carry `process_name`, `window_mode`, `launch_options`. **`[install]`** may carry `branch`, `update_mod`, `estimated_bytes`. `[[backup]]` may carry `exclude` (list of globs). `[[implicit_port]]` `{ offset, label }` names a port kept free next to a declared one. `[[warning]]` `{ text, when|unless }` is shown after the files are written.
- **`[stop]`** (`telnet_port` = a port or field key, `telnet_command` = one line): the panel sends the command to that local console port before closing the window so the world is saved (empyrion `saveandexit 0`, soulmask `saveworld 1`). Sets `telnetPort` / `telnetSaveCommand` on the server entry; ignored if the port value is not 1-65535.
- **`[[install_step]]`** (executed when a server is created, by `src/server/games/packInstall.js`; `web_install` is still a logged stub; see `[install.web]` below): `type = "copy_if_missing"` (`from`, `to`, optional `guard`: the path whose absence triggers the copy, default `to`; `from` may be a folder, copied recursively without overwriting), `"ini_set"` (`path`, `section`, `set` table of templates), `"web_install"` (`resolver`, `file_name`). Paths are relative to the install folder. Optional `when` / `unless`.
- **`line_set`** install step: `path`, `set` (table of `Key` to template), optional `create` (list of lines used when the file is missing; without it a missing file is skipped with a message). Sectionless `Key=value` patching: replaces `^Key=.*`, appends the key with the file's own line ending if absent, writes only if the content changed. Keys match `[A-Za-z][A-Za-z0-9_.]*`; a commented-out key is left alone (squad `Server.cfg`).
- **`workshop_download`** install step: `app_id`, `ids` (key of an `ids` field), `to`, `layout` = `vpk | folder`, optional `expect` (names or `*.ext` that must be at the item folder top level) and `note` (shown as a warning only if something was installed). Runs SteamCMD anonymously. `vpk`: all items in one call; each package file becomes `to/<id>.vpk` (l4d2). `folder`: one call per item, the item folder is moved to `to/<id>`. An item that cannot be fetched is a warning, never fatal. Empty `ids` does nothing.
- **Parity `validate`**: `"validate": true` in `games/parity/<id>.json` also runs the old `resolveParams` and expects the pack to accept and reject the same values; variants must use already-clean values.
- **`clean_default = true`** (with `default_from`): the fallback value also goes through `strip`, `replace` and `max_len` (cut, not refused) and control-character removal, like a typed value.
- **`config_file.path`** may contain templates (`galaxy/{galaxyName}/modconfig.lua`). The filled path is re-checked when the file is written (relative, forward slashes, no `..`); a bad value throws.
- Templates: an unclosed `{` is an error; write `{{` for a literal brace (a lone `}` is literal).

- **`[install.web]`** (`resolver` = `mojangServerJar | terrariaServerZip`, `version`, `label`, `kind` = `file | zip`, `file_name` for `file`, `expect` list, and `[[install.web.extra]]` entries with `label`, `why`, `hosts`, `url`, `kind`, `bytes`, `sha256`, `signer`, `pick` regex, `expect`, `into`): a download the person must agree to before it runs. `webInstallFromPack(pack)` builds the template-shaped `webInstall` the panel already uses; the resolver fixes the allowed hosts. **`game.requires_eula`** asks for the EULA tick before creation.
- **`[[port]]` `min` / `max`**: a port outside the range throws (minecraft-vanilla: 1 to 65534).
- **`[ui]`** (optional; feeds `GET /templates` through `listingFromPack`, and a pack without it is listed from its old JS definition): `fields` (ordered list of field keys the create form shows), `session_is_address` (bool), `map_choices` (list of `{ code, label }`), and `[ui.field_meta.<key>]` with `label` and `type` (the form control, e.g. `text`, `checkbox`). Ports in the listing come from `[[port]]` (`key`, `label`, `default`); `[[implicit_port]]` entries, including `precaution = true`, become the listing's `implicitPorts`. The web-install label and hosts come from `[install.web]`. `tests/unit/packsListing.test.js` checks the pack listing equals the JS listing for every game that has a `[ui]`.

## Not covered yet

zip installs from GitHub releases (tModLoader), reading a mod's internal name out of a `.tmod` file, `app_set_config`, YAML structure beyond text escaping, nested conditions (OR). A game that needs one stays on its JS definition; note it in `games/UNCONVERTED.md`.

## Parity

`tests/unit/packsParity.test.js` runs every pack against its old JS definition: argv equals the old start script's command line (parsed with Windows rules, via `deriveLaunch`), config file bytes are identical. Extra settings and variants for a game go in `games/parity/<id>.json` as `{ "base": {...}, "variants": [{...}] }`.
