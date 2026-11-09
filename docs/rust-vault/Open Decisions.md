---
tags: [decisions]
---
# Decisions

**Status: all of D-01..D-07 accepted by the user on 2026-11-09**, as recommended below. Reopen one by editing its row and the ADR it affects.

| ID | Decision | Accepted | Why it matters |
|---|---|---|---|
| D-01 | Ship Linux on the **Node app first** (S1–S2), then port to Rust? Or go Rust-only? | **Node first.** | Linux reaches users months earlier. S1 (game packs as data) and the platform interface are needed by Rust anyway, so little is thrown away. Rust-only is cleaner but Linux waits for S4. |
| D-02 | Desktop shell: **Tauri 2** or keep Electron with a Rust sidecar? | **Tauri 2**, but keep Electron until S8. | Tauri drops the bundled Chromium (installer ~10× smaller) but uses WebView2 on Windows / WebKitGTK on Linux, so the UI needs a browser-compat check. Linux server users will mostly run headless anyway. |
| D-03 | Feature policy while rewriting: **freeze** new features on Node, or keep adding them? | **Freeze new features** except fixes and new games (games are data after S1). | Every feature added to Node must be ported again. New games cost nothing once they're TOML. |
| D-04 | Repo layout: Rust in this repo under `rust/`, or a new repo? | **Same repo, `rust/` workspace** | Shared UI, tests, docs and CI; the proxy-fallback needs both side by side. |
| D-05 | Linux targets for the first release | **Ubuntu 22.04/24.04, Debian 12, x86_64**; aarch64 later | Defines the CI matrix. SteamCMD itself is x86-only. |
| D-06 | Game config scripting: when a game needs logic that data can't express, allow **embedded Lua** (mlua) or require a Rust change? | **Embedded Lua, sandboxed, only for those few games** | Keeps 'new game = no recompile'. Survey result: 88 of 88 defs contain logic, but ~15 need more than a declarative schema; see S1 survey results. Add built-in step types first, Lua last. |
| D-07 | Where to put this vault | **Committed under `docs/`** once the user asks for a commit | Currently `rust-vault/` is untracked and not gitignored. Not committed yet. |
