#!/bin/sh
# Installs GodlyPanel from an unpacked release tarball (run as root from the unpacked folder).
set -eu
[ "$(id -u)" -eq 0 ] || { echo "Run as root (sudo ./install.sh)" >&2; exit 1; }
command -v node >/dev/null 2>&1 || { echo "Node.js 20 or newer is required (https://nodejs.org)." >&2; exit 1; }
major=$(node -p 'process.versions.node.split(".")[0]')
[ "$major" -ge 20 ] || { echo "Node.js 20 or newer is required (found $(node -v))." >&2; exit 1; }

here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$here/../.." 2>/dev/null && pwd)
[ -f "$src/src/server/index.js" ] || src="$here"
dest=/opt/godlypanel

id -u godlypanel >/dev/null 2>&1 || useradd --system --create-home --home-dir /var/lib/godlypanel --shell /usr/sbin/nologin godlypanel
mkdir -p "$dest" /var/lib/godlypanel
cp -a "$src/." "$dest/"
rm -rf "$dest/packaging/linux/.keep"
chown -R root:root "$dest"
chown -R godlypanel:godlypanel /var/lib/godlypanel
chmod 700 /var/lib/godlypanel
install -m 644 "$dest/packaging/linux/godlypanel.service" /etc/systemd/system/godlypanel.service
systemctl daemon-reload
systemctl enable --now godlypanel
echo "GodlyPanel is running on http://127.0.0.1:3000. Logs: journalctl -u godlypanel -f"
