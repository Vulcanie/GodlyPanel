# Game pack schema v1

A pack is one TOML file, `games/<id>.toml`. The loader and validator are `src/server/games/packs.js` (the source of truth; if this page and the validator disagree, the validator wins). `games/abiotic.toml` is the reference example.

All paths are relative to the install folder (install dir plus `install.layout_root`), use forward slashes, and never contain `..`.

## Tables

- `schema = 1` (required).
- `[game]`: `id` (lowercase, digits, dashes; same as the old JS file name), `name`, `type`, `method` (all required).
- `[install]`: `steam_app_id`, `store_app_id`, `shared`, `layout_root` (mirrors the old `updateAppId`, `storeAppId`, `sharedInstall`, `installLayoutRoot`).
- `[[field]]`: `key`, `label`, `type` = `text | password | int | bool | enum`. Optional: `default`, `default_from` (another key used when the value is empty), `min`, `max` (int: below min gives `default`, above max gives max, non-numbers give `default`; with `overflow = "default"` above max also gives `default`, matching the old `wholeNumber`), `values` (enum), `choices` (list of suggested strings for the UI; not enforced), `required` (empty after defaults throws), `max_len`, `pattern` (regex tested on the trimmed value; a mismatch throws, as the old `cfgText` did). Text values are trimmed. `strip` (text only): a regex; every match is removed and whitespace is collapsed, applied before `pattern` and `max_len`. Use it where the old definition silently cleaned a value instead of rejecting it.
- `[[derive]]`: `key`, `from`, `add`: a computed port or number, `values[key] = values[from] + add`, usable in templates.
- `[[port]]`: `key`, `label`, `default`, `proto` = `udp | tcp`.
- `[launch]`: `cwd`, `exe` (or `[launch.windows]` / `[launch.linux]` with their own `exe`, optional `args`, `args_if`, `env`), `args` (list; each entry is a template string that becomes exactly one argv element, or an inline `{ when = "<key>", arg = ... }` / `{ unless = ... }` that keeps its position in the order), `args_if` (list of `{ when = "<key>", arg = "<template>" }` or `{ unless = ... }`, appended at the end; `arg` may also be a list of templates, giving several argv elements, e.g. `["+sv_setsteamaccount", "{gslt}"]`; `when` appends only when the value is non-empty, non-zero, not false; `unless` is the opposite), `[launch.env]` (templates).
- `[[config_file]]` (any number): `kind = "lines"` writes `lines`, a list of templates or `{ text, when | unless }` (Source `.cfg`, plain text); `kind = "ini"` has `path`, `section`, `[config_file.defaults]` (ordered `Key = "value"` strings, templates allowed), optional `eol = "lf"` (default CRLF). Written when a server is created. Both kinds end with a trailing empty line.
- `[[backup]]`: `path`, `label`. `[[log]]`: `kind = "dir" | "file"`, `path`, `label`.

## Templates

`{key}` is replaced by a field, port, or built-in value (`name`, `installDir`, `steamCmdExe`, `slug`). `{{` and `}}` are literal braces. There is no shell: the result is an argv array, so quotes, spaces and `%` in a value need no escaping and cannot change what runs. Control characters are stripped from text and password values.

## Not covered yet (needs a step type, see S1 stage note)

SteamCMD workshop or mod download, web installs, copy-if-missing, in-place ini edits, generated secrets, JSON and YAML config (needs escaping filters), nested conditions. A game that needs one of these stays on its JS definition until the step type exists; note it in `games/UNCONVERTED.md`.

## Parity

`tests/unit/packsParity.test.js` runs every pack against its old JS definition: argv equals the old start script's command line (parsed with Windows rules, via `deriveLaunch`), config file bytes are identical. Extra settings and variants for a game go in `games/parity/<id>.json` as `{ "base": {...}, "variants": [{...}] }`.
