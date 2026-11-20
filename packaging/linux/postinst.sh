#!/bin/sh
# Run by the .deb and .rpm after install (the Tauri bundler's after-install script): the service user and folders. The unit is
# installed but left for the administrator to enable (systemctl enable --now godlypanel), because a desktop install uses the app instead.
set -e
id -u godlypanel >/dev/null 2>&1 || useradd --system --home-dir /var/lib/godlypanel --shell /usr/sbin/nologin godlypanel || true
mkdir -p /var/lib/godlypanel /etc/godlypanel
chown godlypanel:godlypanel /var/lib/godlypanel /etc/godlypanel 2>/dev/null || true
chmod 700 /var/lib/godlypanel /etc/godlypanel
