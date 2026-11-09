---
tags: [architecture]
status: proposed
---
# Target architecture

## Shape
```
godlypanel (repo)
├── ui/                    React + Vite — unchanged until S8
├── src/server/            Node server — shrinks stage by stage, deleted in S9
├── electron/              Electron shell — replaced in S8 (see D-02)
├── rust/                  Cargo workspace (new)
│   ├── crates/
│   │   ├── gp-core          domain types, errors, ids, config + data-dir layout
│   │   ├── gp-store         atomic JSON files, schema versions, migrations
│   │   ├── gp-platform      OS abstraction traits + win/ linux/ impls   (only crate allowed `unsafe`)
│   │   ├── gp-games         game-pack loader, argv/template renderer, Lua sandbox (optional)
│   │   ├── gp-process       server lifecycle, registry, crash policy, resource stats, log capture
│   │   ├── gp-protocols     RCON (Source + Minecraft), telnet, query (gamedig), A2S
│   │   ├── gp-install       steamcmd, downloads (verified), zip/tar, mod sources, bundles
│   │   ├── gp-backup        archives, destinations (local/S3), restore, retention
│   │   ├── gp-auth          bcrypt, JWT, sessions, roles, login limiter
│   │   ├── gp-integrations  discord, email, cloudflared, tailscale, community
│   │   ├── gp-update        signed self-update, update safety
│   │   └── gp-api           axum routes, middleware, SSE hub, static UI, Node proxy fallback
│   └── bins/
│       ├── godlyd           the daemon (headless; what Linux servers run)
│       └── godlyctl         small CLI (status, start/stop, create admin, migrate)
├── games/                 *.toml game packs (S1) — loaded at runtime, not compiled in
└── shell/ (S8)            Tauri 2 app: tray, window, starts godlyd
```

## Runtime
- `godlyd` = tokio + axum. Serves the REST + SSE API the UI already uses, serves the built UI as static files, owns every game-server child process.
- Desktop (Windows, optionally Linux): the Tauri shell starts `godlyd` and shows the UI in a webview. Headless Linux: systemd unit runs `godlyd`; use a browser.
- During migration `godlyd` forwards unported routes to the Node server on a private loopback port ([[ADR-001 Strangler migration]]).

## Old → new mapping (full detail in [[Inventory Index]])
| Node today | Rust home |
|---|---|
| `routes/*`, `middleware/*`, `sseHub` | `gp-api`, `gp-auth` |
| `config/*`, `data/*Store`, `util/atomicJson`, `util/safePath` | `gp-store`, `gp-core` |
| `data/games/*.js` (89), `gameTemplates`, `launchOptions` | `games/*.toml` + `gp-games` |
| `serverControl/Lifecycle/Processes/Windows`, `processRegistry`, `crashWatcher/Policy`, `windowlessLauncher`, `serverResourceStats`, `launchCapture`, `portProbe` | `gp-process` + `gp-platform` |
| `rconClient`, `telnetClient`, `pollingService`, `playerTracker`, `valheimPlayers` | `gp-protocols` |
| `steamCmdProvisioner`, `serverCreationService`, `webInstall`, `zipInstall`, `modService`, `modSources/*`, `bundleImport`, `serverBundle`, `cloneService` | `gp-install` |
| `backupService`, `backupDestinations`, `s3Client`, `scheduler` | `gp-backup` |
| `discord*`, `notifier`, `cloudflared`, `tailscale`, `community*`, `packShare` | `gp-integrations` |
| `selfUpdate`, `updateService`, `panelUpdate`, `updateSafety`, `util/updateSignature` | `gp-update` |
| `electron/main/*`, `resources/scripts/*.ps1` | Tauri shell + `gp-platform` |

## Library choices (proposed — see [[ADR-005 Rust stack]])
tokio, axum, tower-http, serde / serde_json / toml, reqwest (rustls, no OpenSSL), tracing, thiserror/anyhow, bcrypt, jsonwebtoken, zip, tar + flate2, aws-sdk-s3, lettre (email), twilight or serenity (Discord), sysinfo, nix (Linux), windows-sys (Windows), tempfile, proptest, wiremock.
