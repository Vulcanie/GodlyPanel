# Upgrading to 1.0

1.0 replaces the program that runs the panel. The same interface, the same accounts, servers, backups and settings; underneath, one small native program (`godlyd`) now does what Node.js and Electron did. It also runs on Linux.

## What you need to do

1. **Back up the `data` folder** (copy it somewhere). The migration below makes its own copy too, but a copy of your own costs nothing.
2. **Install 1.0** the way you installed before (Windows installer or the in-panel update; on Linux see [linux-install.md](linux-install.md)).
3. **Start it.** Your data is read as it is. The one-time migration below is optional on a normal start and runs when you ask for it.

## The data migration (`godlyctl migrate`)

Nothing about your data changes until you run it. It does two small things:

- adds a `schemaVersion` to the core files (`config.json`, `users.json`, `roles.json`, `servers.json`, `schedules.json`, `presets.json`, `appearance.json`) that don't have one;
- rewrites Windows paths (`C:\games\x`, `\\host\share`) in `servers.json` and `config.json` to forward-slash paths (`C:/games/x`), which both Windows and Linux read.

```powershell
godlyctl migrate --dry-run    # shows what would change, writes nothing
godlyctl migrate              # does it
```

Before it changes a file it copies it to `<data>/backups-migration/<time>/`. A file it cannot read stops the whole run before anything is written. Running it twice is harmless ("already up to date").

## Going back to 0.x

Stop the panel, copy the files from the newest `backups-migration/<time>/` folder over the ones in `data`, and install the 0.x release again. Game servers are separate programs, not children of the panel, so switching versions does not touch them.

## What is different

- **No Node.js and no Electron.** The window is a small native shell (WebView2 on Windows). Nothing to install first.
- **Linux is supported** (Ubuntu 22.04/24.04, Debian 12, x86_64): `.deb`, `.rpm`, a tarball, a systemd unit and a Docker image. See [linux-install.md](linux-install.md).
- **Updates** are verified (signed) and applied by the app itself on both systems.
- **Games** are described by data files in `games/` (one `.toml` each), so a new game is a file, not code.

## Known limits in 1.0

These behave differently from 0.x. Each one is small, and none loses data.

- Games that needed custom code in 0.x are kept as data, with a few settings that now need doing by hand: per-map settings copies for newly created ARK Ascended maps (servers you already have keep theirs), and the Windrose first-boot description patch. Each pack's header comment lists exactly what it leaves out.
- Window titles and CPU priority classes that 0.x set on some game windows are not set.
- The "firewall advice" in the ports view is empty on Linux.
- Self-update on the Tauri shell always replaces the whole package.

Report anything else on the issue tracker with the log from `<data>/logs`.
