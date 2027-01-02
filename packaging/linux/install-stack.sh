#!/bin/sh
# Installs GodlyPanel from the stack tarball (godlypanel-<version>-linux-<arch>.tar.gz): godlyd and godlystack are in
# it,. Run as root from the unpacked folder. Use --user for a per-user install with no root.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$here/../.." && pwd)
[ -x "$src/bin/godlystack" ] || { echo "Run this from the unpacked GodlyPanel folder (bin/godlystack is missing)." >&2; exit 1; }

# The panel's icon in the applications menu, under the folder given. It opens the panel in the browser.
add_menu_entry() {
	install -D -m 644 "$here/godlypanel-web.desktop" "$1/applications/godlypanel-web.desktop"
	install -D -m 644 "$here/godlypanel.png" "$1/icons/hicolor/256x256/apps/godlypanel-web.png"
}

if [ "${1:-}" = "--user" ]; then
	dest="${XDG_DATA_HOME:-$HOME/.local/share}/godlypanel"
	mkdir -p "$dest" "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
	cp -a "$src/." "$dest/"
	install -m 644 "$here/godlypanel-user.service" "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/godlypanel.service"
	systemctl --user daemon-reload
	systemctl --user enable --now godlypanel
	add_menu_entry "${XDG_DATA_HOME:-$HOME/.local/share}"
	echo "GodlyPanel is running for $USER on http://127.0.0.1:8765. Logs: journalctl --user -u godlypanel -f"
	exit 0
fi

[ "$(id -u)" -eq 0 ] || { echo "Run as root (sudo ./install-stack.sh), or use --user." >&2; exit 1; }
dest=/opt/godlypanel
id -u godlypanel >/dev/null 2>&1 || useradd --system --create-home --home-dir /var/lib/godlypanel --shell /usr/sbin/nologin godlypanel
mkdir -p "$dest" /var/lib/godlypanel /etc/godlypanel
# A running program can't be written over. Stopping the panel leaves game servers running (KillMode=process).
if systemctl is-active --quiet godlypanel; then systemctl stop godlypanel; fi
cp -a "$src/." "$dest/"
chown -R root:root "$dest"
chown -R godlypanel:godlypanel /var/lib/godlypanel /etc/godlypanel
chmod 700 /var/lib/godlypanel /etc/godlypanel
install -m 644 "$here/godlypanel-stack.service" /etc/systemd/system/godlypanel.service
# The updater behind the panel's "Update now": root's own folder says it is there, and for which install.
install -m 644 "$here/godlypanel-update.path" /etc/systemd/system/godlypanel-update.path
install -m 644 "$here/godlypanel-update.service" /etc/systemd/system/godlypanel-update.service
install -d -m 755 /var/lib/godlypanel-update
echo "$dest" > /var/lib/godlypanel-update/ready
chmod 644 /var/lib/godlypanel-update/ready
systemctl daemon-reload
systemctl enable --now godlypanel-update.path
systemctl enable --now godlypanel
add_menu_entry /usr/share
echo "GodlyPanel is running on http://127.0.0.1:8765. Logs: journalctl -u godlypanel -f"
