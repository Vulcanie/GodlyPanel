---
tags: [adr]
status: accepted
---
# ADR-003 Game packs as data (TOML), argv-based launch

**Problem:** `src/server/data/games/*.js` (89 files, ~14k lines) are executable modules. Each has `buildStartScript(p)` that returns a Windows `.bat` string (`@echo off`, `cd /d "%~dp0…"`, `start /MIN "title" game.exe args`), plus input sanitisers for cmd metacharacters (`% & | < > ^ !`), `buildServerEntry(p)` with backslash paths and `processName: "…exe"`, backup paths, log locations and config-file builders. This can't be ported to Rust one-by-one, and doing Linux by hand means rewriting all 89 again.

**Decision:** Replace them with declarative **game packs**: one TOML file per game in `games/`, loaded at runtime.

A pack declares: id/name/type, Steam app ids, install layout, fields + `fieldMeta`, ports (key, label, default, protocol), per-OS launch (`[launch.windows]`, `[launch.linux]`): working dir, executable, **argv list with `{placeholders}`** and conditional parts, env vars, process name; config files and their default content templates; backup paths; log locations; RCON/query settings; mod support; Linux notes (native / wine / unsupported — see [[Linux Strategy]]).

**Launch becomes argv, not a script.** The daemon spawns the executable directly with an argument vector. That removes cmd quoting entirely (the injection class the sanitisers guard against), works identically on Linux, and removes the need for `.bat` generation. The Windows "start script" is still *written* for users who want to run by hand (generated from the argv) but is not what the panel runs.

**Escape hatch:** the few games that need real logic (computed values, conditional files) get a small sandboxed Lua hook ([[Open Decisions]] D-06). [[S1 Game packs as data]] measures how many.

**Process:** a converter script evaluates each JS definition with sample inputs and emits TOML; a parity test asserts the new argv equals the old script's command line for a matrix of inputs. The Node server loads TOML packs too (flag), so S1 is shippable before any Rust.

**Also:** the React UI has its own copy of game metadata (`ui/src/catalog/games/*`, 90 files). S1 decides whether the UI fetches pack metadata from the API instead of duplicating it.

## Schema requirements from the game-def survey (2026-11-09)
All 88 surveyed defs contain logic ([[game-defs-survey-a]], [[game-defs-survey-b]]). The schema must cover declaratively: typed fields with min/max/pattern/required, conditional args, and config-file templates (ini/cfg/json/xml/properties). It also needs built-in step types for the ~15 games with real procedures: `steamcmd_workshop`, `web_install` (pinned SHA-256), `copy_if_missing`, `ini_set`, `random_secret`. Lua is the last resort. See S1 survey results in [[S1 Game packs as data]].
