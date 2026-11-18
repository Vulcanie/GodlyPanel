# Runtime profiles

`games/runtime/profiles.toml` holds what the panel does with a game that is **running**, keyed by the server entry's `type` string (exact, case sensitive; the Palworld type really is `Palword`). Packs say how a game is created and launched; this file says how it is talked to.

| key | meaning |
|---|---|
| `stop_command` | RCON command that shuts the server down cleanly (default `DoExit`) |
| `stop_grace_secs` | time a closing server gets before it is forced (default 15) |
| `rcon_dialect` | `source` (replies matched by id) or `sequential` (Conan, Palworld) |
| `players_command`, `players_parse` | how the player list is asked for and read: `numbered`, `dash`, `json_display_name` |
| `save` | command that forces a world save |
| `save_pause_off`, `save_pause_on` | commands around a live backup copy (set together) |
| `broadcast`, `broadcast_quotes` | announcement template with `{message}`; `apostrophe` turns `"` into `'` |
| `no_reply` | regex of commands the game never answers |
| `names_from_log` | the query counts players but names none; read names from the server log |

A type with no `[[game]]` table gets `[default]`. The Rust crate `gp-games` reads this file; `tests/unit/runtimeProfiles.test.js` keeps it equal to the JS tables until they are removed in S9.
