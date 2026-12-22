#!/bin/bash
set -eu
command -v python3 >/dev/null
command -v systemd-run >/dev/null
command -v sudo >/dev/null
install -d -m 755 /etc/sudoers.d
command -v visudo >/dev/null || { echo 'Install sudo before upgrading'; exit 1; }
install -d -m 755 -o lobby -g lobby /var/lib/gameplane-games
install -m 755 -o root -g root "$(dirname "$0")/gameplane-run" /usr/local/bin/gameplane-run
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
echo 'lobby ALL=(root) NOPASSWD: /usr/local/bin/gameplane-run' >"$tmp"
visudo -cf "$tmp"
install -m 440 -o root -g root "$tmp" /etc/sudoers.d/gameplane-run
