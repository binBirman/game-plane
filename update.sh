#!/usr/bin/env bash
# Linux x86_64, systemd, standard Game Plane layout.
# bash update.sh [0.8.0]   or   sudo bash update.sh --local /path/gameplane-0.8.0.tar.gz
set -euo pipefail
if (( EUID != 0 )); then exec sudo bash "$0" "$@"; fi
umask 077
die() { echo "ERROR: $*" >&2; exit 1; }
[[ $(uname -sm) == "Linux x86_64" ]] || die "Requires Linux x86_64"
exec 9>/run/lock/gameplane-update.lock
flock -n 9 || die "Another update is running"
repo=https://github.com/binBirman/game-plane/releases
fetch() { curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --connect-timeout 15 "$@"; }
local_file=
if [[ ${1:-} == --local && $# == 2 ]]; then
    local_file=$(realpath "$2")
    version=$(basename "$local_file" .tar.gz)
    version=${version#gameplane-}
elif (( $# == 0 )); then
    url=$(fetch -o /dev/null -w '%{url_effective}' "$repo/latest")
    version=${url##*/v}
elif (( $# == 1 )); then
    version=${1#v}
else
    die "Usage: bash update.sh [version]"
fi
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Invalid version: $version"
current=unknown
if [[ -f /etc/lobby/version ]]; then current=$(cat /etc/lobby/version); fi
echo "Game Plane: $current -> $version"
if [[ $current == "$version" ]]; then echo "Already installed"; exit 0; fi
if [[ $current != unknown ]]; then
    [[ $(printf '%s\n' "$current" "$version" | sort -V | head -1) == "$current" ]] || die "Downgrade refused"
fi
systemctl is-active --quiet lobby.service || die "Requires an active lobby.service"
envfile=/etc/lobby/lobby.env
db=$(sed -n 's/^LOBBY_DATABASE_URL=//p' "$envfile")
[[ ${db%%\?*} == sqlite:///var/lib/lobby/* && $db != *'..'* ]] || die "Database must be under /var/lib/lobby"
bind=$(sed -n 's/^LOBBY_BIND=//p' "$envfile")
bind=${bind:-127.0.0.1:8192}
bind=${bind/#0.0.0.0:/127.0.0.1:}
health() {
    systemctl is-active --quiet lobby.service &&
    curl --noproxy '*' -fsS --max-time 3 "http://$bind/api/games" |
        python3 -c 'import json,sys; assert isinstance(json.load(sys.stdin)["games"],list)'
}
ready() {
    for i in {1..15}; do
        if health 2>/dev/null; then return 0; fi
        sleep 1
    done
    return 1
}
health || die "Current service failed preflight"
work=$(mktemp -d /var/tmp/gameplane.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
name=gameplane-$version
file=$name.tar.gz
cd "$work"
for asset in "$file" "$file.sha256"; do
    if [[ -n $local_file ]]; then
        cp "$(dirname "$local_file")/$asset" "$asset"
    else
        fetch "$repo/download/v$version/$asset" -o "$asset"
    fi
done
read -r digest filename < "$file.sha256"
[[ $filename == "$file" && $digest =~ ^[a-fA-F0-9]{64}$ ]] || die "Invalid checksum file"
printf '%s  %s\n' "$digest" "$file" | sha256sum -c -
tar -xzf "$file" --no-same-owner
cd "$name"
[[ $(cat VERSION) == "$version" ]] || die "Version mismatch"
for f in lobby tictactoe take_your_position; do [[ -x $f ]] || die "Missing executable: $f"; done
bash -n upgrade.sh
mkdir -p /var/backups
backup=$(mktemp -d /var/backups/gameplane-$(date +%Y%m%d-%H%M%S).XXXXXX)
echo "Backup: $backup"
paths=(etc/lobby var/lib/lobby etc/systemd/system/lobby.service usr/local/bin/{lobby,tictactoe,take_your_position,gameplane-run} etc/sudoers.d/gameplane-run)
saved=false
recover() {
    trap - ERR INT TERM HUP
    set -e
    echo "Update failed. Restoring from $backup" >&2
    if $saved; then
        systemctl stop lobby.service
        # Restore a consistent SQLite directory, including any original WAL files.
        mv /var/lib/lobby "/var/lib/lobby.failed-$(basename "$backup")"
        mv /etc/lobby "/etc/lobby.failed-$(basename "$backup")"
        tar -C / -xpf "$backup/old.tar"
        systemctl daemon-reload
    fi
    systemctl restart lobby.service
    ready || die "Recovery failed; inspect journalctl -u lobby"
    echo "Previous service restored" >&2
    exit 1
}
trap recover ERR INT TERM HUP
systemctl stop lobby.service
tar -C / -cpf "$backup/old.tar" "${paths[@]}"
saved=true
umask 022
bash upgrade.sh --no-restart --skip-verify
systemctl start lobby.service
ready
install -m 644 VERSION /etc/lobby/version
trap - ERR INT TERM HUP
echo "Game Plane $version is ready"
