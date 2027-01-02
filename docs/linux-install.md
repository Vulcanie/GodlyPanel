# Installing GodlyPanel on Linux

Supported: Ubuntu 22.04 / 24.04 and Debian 12, x86_64. GodlyPanel is one native program (`godlyd`); nothing else has to be installed first. Games need their own runtimes (for example `openjdk-21-jre-headless` for Minecraft). You reach the panel in a browser, or with the desktop app if you installed the `.deb`/`.rpm`.

## Install (headless server: tarball)

```bash
tar -xzf godlypanel-*-linux-x64.tar.gz
cd godlypanel
sudo ./packaging/linux/install-stack.sh
```

This creates a `godlypanel` system user, copies the app to `/opt/godlypanel`, keeps data in `/var/lib/godlypanel` and secrets in `/etc/godlypanel` (both mode 700), and enables the `godlypanel` service. It also adds a **GodlyPanel** icon to the applications menu (with `--user` too), which opens `http://127.0.0.1:8765` in the browser; if you change the port, edit `godlypanel-web.desktop` to match.

```bash
systemctl status godlypanel
journalctl -u godlypanel -f
```

The panel listens on `127.0.0.1:8765`. Change `GHP_PORT`, `GHP_DATA_DIR` or `GHP_SECRETS_DIR` with `sudo systemctl edit godlypanel` (add a `[Service]` section with `Environment=...`), then `sudo systemctl restart godlypanel`. Put the panel behind a reverse proxy with TLS if it is reachable from outside your network (see [REMOTE_ACCESS.md](REMOTE_ACCESS.md)).

For one user with no root: `./packaging/linux/install-stack.sh --user` (a systemd user service, data under `~/.local/share`).

## Updating

A headless system install (the tarball with `install-stack.sh`, run as root) updates from the panel: Settings, then Updates, then **Update now**. Data stays, and running game servers keep running.

The panel only downloads the release. A small root-owned service (`godlypanel-update.path` starts `godlypanel-update.service`) checks the release's signature again, swaps the new files into `/opt/godlypanel`, and puts the old version back if the new one doesn't come up. Its log is `/var/lib/godlypanel-update/update.log`. Changes to the systemd units themselves need `install-stack.sh` to be run again.

`--user`, `.deb`, `.rpm` and Docker installs are updated the way they were installed.

## Install (desktop: .deb / .rpm)

```bash
sudo apt install ./godlypanel_*_amd64.deb     # Debian/Ubuntu
sudo dnf install ./godlypanel-*.x86_64.rpm    # Fedora-family
```

The desktop app starts the panel itself. To run it as a service instead, enable the unit the package installed: `sudo systemctl enable --now godlypanel`.

## Docker

```bash
docker run -d --name godlypanel -p 8765:8765 -v gp-data:/data -v gp-secrets:/data-secrets godlypanel
```

## SteamCMD games

SteamCMD is downloaded by the panel and needs 32-bit libraries:

```bash
sudo dpkg --add-architecture i386
sudo apt update
sudo apt install lib32gcc-s1 lib32stdc++6 ca-certificates
```

## Windows-only servers (ARK: Survival Ascended)

ARK has no Linux server, so the panel downloads the Windows one and runs it under Wine (tested with Debian 13's Wine 10.0). Install Wine yourself; the panel never installs system packages:

```bash
sudo apt install wine wine64 wine32:i386
```

Each install keeps its own Wine prefix in `.wine` inside the server folder. Allow about 12 to 20 GB of memory for each map.

## Firewall

The panel does not change firewall rules on Linux; open the ports yourself.

- ufw: `sudo ufw allow 25565/tcp`
- firewalld: `sudo firewall-cmd --permanent --add-port=25565/tcp && sudo firewall-cmd --reload`
- nftables/iptables: add an accept rule for the port in your input chain.

## Differences from Windows

- Servers are started directly as background processes (own process group); Stop sends SIGTERM, then SIGKILL after the grace period. They are not children of the panel: restarting the panel does not stop them.
- No server windows and no firewall-rule button. Use the console and log views.
- Updates: see [Updating](#updating) below.
- Games whose server only runs on Windows are hidden from the Create list, except those run under Wine (ARK).

## Uninstall

```bash
sudo systemctl disable --now godlypanel godlypanel-update.path
sudo rm -rf /opt/godlypanel /var/lib/godlypanel-update /etc/systemd/system/godlypanel.service /etc/systemd/system/godlypanel-update.*
sudo rm -f /usr/share/applications/godlypanel-web.desktop /usr/share/icons/hicolor/256x256/apps/godlypanel-web.png
# Data is kept; remove it with: sudo rm -rf /var/lib/godlypanel /etc/godlypanel
```
