# Installing GodlyPanel on Linux

Supported: Ubuntu 22.04 / 24.04 and Debian 12, x86_64. The Linux build is the same Node app as on Windows, run headless as a systemd service; you reach it in a browser.

## Install

1. Install Node.js 20 or newer (`node -v`). Games need their own runtimes (for example `openjdk-21-jre-headless` for Minecraft).
2. Download `godlypanel-<version>-linux.tar.gz`, then:

```bash
tar -xzf godlypanel-*-linux.tar.gz
cd godlypanel
sudo ./packaging/linux/install.sh
```

This creates a `godlypanel` system user, copies the app to `/opt/godlypanel`, keeps data in `/var/lib/godlypanel` (mode 700), and enables the `godlypanel` service.

```bash
systemctl status godlypanel
journalctl -u godlypanel -f
```

The panel listens on port 3000. Change `GHP_PORT`, `GHP_DATA_DIR` or `GHP_UI_DIR` with `sudo systemctl edit godlypanel` (add an `[Service]` section with `Environment=...`), then `sudo systemctl restart godlypanel`. Put the panel behind a reverse proxy with TLS if it is reachable from outside your network.

## SteamCMD games

SteamCMD is downloaded by the panel and needs 32-bit libraries:

```bash
sudo dpkg --add-architecture i386
sudo apt update
sudo apt install lib32gcc-s1 lib32stdc++6 ca-certificates
```

## Firewall

The panel does not change firewall rules on Linux; it shows the commands for the tool it finds.

- ufw: `sudo ufw allow 25565/tcp`
- firewalld: `sudo firewall-cmd --permanent --add-port=25565/tcp && sudo firewall-cmd --reload`
- nftables/iptables: add an accept rule for the port in your input chain.

## Differences from Windows

- Servers are started directly as background processes (own process group); Stop sends SIGTERM, then SIGKILL after the grace period.
- No server windows, tray icon, or firewall-rule button. Use the console/log views.
- Self-update is off: upgrade by installing a newer tarball over the old one (`sudo ./packaging/linux/install.sh`; your data stays).
- Only games with a Linux-runnable launch appear in the Create list (Minecraft vanilla at the moment). Windows-only games are hidden.

## Uninstall

```bash
sudo systemctl disable --now godlypanel
sudo rm -rf /opt/godlypanel /etc/systemd/system/godlypanel.service
# Data is kept; remove it with: sudo rm -rf /var/lib/godlypanel
```
