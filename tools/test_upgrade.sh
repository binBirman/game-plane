#!/usr/bin/env bash
# Run only in a disposable GitHub-hosted Ubuntu runner.
set -euo pipefail
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
[[ ! -e /etc/lobby && ! -e /var/lib/lobby ]]
root=$PWD
version=$1
package="$root/dist/gameplane-$version.tar.gz"
check() {
    curl -fsS --retry 8 --retry-connrefused --retry-delay 1 http://127.0.0.1:8192/api/games |
        python3 -c 'import json,sys; assert {g["type"] for g in json.load(sys.stdin)["games"]} >= {"tictactoe","take_your_position"}'
}
install_package() {
    (cd "$1" && sudo bash install.sh)
    check
}
tar -xzf "$package" -C dist
new="$root/dist/gameplane-$version"
if [[ $2 == fresh ]]; then
    install_package "$new"
    test "$(cat /etc/lobby/version)" = "$version"
    sudo bash update.sh --local "$package"
    exit
fi
previous=$(git tag --list 'v[0-9]*' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1)
echo "Testing $previous -> v$version"
mkdir old
if [[ $previous == v0.7.0 ]]; then
    # v0.7.0 has a tag but no GitHub Release assets.
    git archive "$previous" | tar -x -C old
    (cd old && cargo build --workspace --locked --quiet && cp target/debug/{lobby,tictactoe,take_your_position} packaging/)
    install_package old/packaging
else
    archive="gameplane-${previous#v}.tar.gz"
    (cd old && for f in "$archive" "$archive.sha256"; do
        curl -fsSL "https://github.com/$GITHUB_REPOSITORY/releases/download/$previous/$f" -o "$f"
    done && sha256sum -c "$archive.sha256" && tar -xzf "$archive")
    install_package "old/gameplane-${previous#v}"
fi
sudo -u lobby python3 - <<'PY'
import sqlite3
with sqlite3.connect("/var/lib/lobby/lobby.db") as db:
    db.execute("INSERT INTO users(username,nickname,password_hash) VALUES('qa','qa','fixture')")
    db.execute("INSERT INTO match_history(instance,game,summary) VALUES(123,'tictactoe','{}')")
PY
sudo sha256sum /etc/lobby/{games.toml,lobby.env} > config.sha
sha256sum /usr/local/bin/{lobby,tictactoe,take_your_position} > old.sha
mkdir broken
sed -i 's|^ExecStart=.*|ExecStart=/usr/bin/false|' "$new/lobby.service"
(cd dist && tar -czf "../broken/gameplane-$version.tar.gz" "gameplane-$version")
(cd broken && sha256sum "gameplane-$version.tar.gz" > "gameplane-$version.tar.gz.sha256")
if sudo bash update.sh --local "$root/broken/gameplane-$version.tar.gz" >rollback.log 2>&1; then exit 1; fi
cat rollback.log
grep -q 'Previous service restored' rollback.log
sha256sum -c old.sha
check
sudo bash update.sh --local "$package"
check
test "$(cat /etc/lobby/version)" = "$version"
sudo sha256sum -c config.sha
sudo -u lobby python3 - <<'PY'
import sqlite3
db = sqlite3.connect("/var/lib/lobby/lobby.db")
assert db.execute("SELECT nickname FROM users WHERE username='qa'").fetchone() == ("qa",)
assert db.execute("SELECT game FROM match_history WHERE instance=123").fetchone() == ("tictactoe",)
assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
db.execute("SELECT * FROM friendships")
PY
