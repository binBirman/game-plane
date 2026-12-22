# Run in PowerShell 7 on the Windows development machine.
$ErrorActionPreference='Stop'
$dir=$null
$stage=$null
$version = (Get-Content (Join-Path $PSScriptRoot '../Cargo.toml') -Raw | Select-String '(?m)^version = "([0-9.]+)"').Matches[0].Groups[1].Value
$name="gameplane-$version.tar.gz"
Push-Location -LiteralPath (Split-Path $PSScriptRoot -Parent)
try {
    $dist=Join-Path $PWD 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    if((Test-Path -LiteralPath "$dist/$name") -or (Test-Path -LiteralPath "$dist/$name.sha256")){
        throw 'Move the existing archive and checksum aside before rebuilding'
    }
    $stage=Join-Path $dist ('.verify-'+[guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $stage | Out-Null
    $files=@(git ls-files --cached --others --exclude-standard -- Cargo.toml Cargo.lock crates tools packaging build.sh update.sh README.md)
    if($LASTEXITCODE -or !$files){throw 'Source file enumeration failed'}
    $archive=Join-Path $stage 'source.tgz'
    tar -czf $archive @files
    if($LASTEXITCODE){throw 'Source transfer failed'}
    $hash=(Get-FileHash $archive).Hash.ToLower()
    $candidate=ssh -o BatchMode=yes -o ConnectTimeout=8 game-plane-vm 'mktemp -d /tmp/gameplane07.XXXXXXXX'
    if($LASTEXITCODE -or $candidate -isnot [string] -or $candidate -cnotmatch '\A/tmp/gameplane07\.[A-Za-z0-9]{8}\z'){throw 'VM temporary directory unavailable'}
    $dir=$candidate
    Write-Output $dir
    scp -o BatchMode=yes $archive "game-plane-vm:${dir}/source.tgz"
    if($LASTEXITCODE){throw 'Source transfer failed'}
    $script=@'
set -eu
umask 022
cd WORK
echo 'HASH  source.tgz' | sha256sum -c -
tar xzf source.tgz
source ~/.cargo/env 2>/dev/null || true
sed -i 's/\r$//' update.sh build.sh packaging/*.sh packaging/gameplane-run packaging/*.service packaging/*.example packaging/*.toml
for f in build.sh packaging/*.sh packaging/gameplane-run; do bash -n "$f"; done
uname -m; systemd --version | head -1
df -h . | tail -1

cargo build --workspace --locked -q 2>build.log || { tail -30 build.log; exit 1; }
cargo test --workspace --locked -q 2>tests.log || { tail -30 tests.log; exit 1; }
python3 -B tools/test_admin.py
python3 -B tools/test_typ.py
python3 -B tools/test_tickets.py
python3 -B tools/test_game_package.py
echo TESTS_OK
# The QA service and its database are isolated from other projects.
mkdir qa
sed "s|/usr/local/bin/|$PWD/target/debug/|g" packaging/games.toml >qa/games.toml
cd qa
export LOBBY_GAMES_TOML="$PWD/games.toml" LOBBY_BIND=127.0.0.1:18707 LOBBY_DATABASE_URL='sqlite://qa.db?mode=rwc'
../target/debug/lobby >qa.log 2>&1 &
pid=$!
stop_qa() {
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
trap stop_qa EXIT
trap 'exit 130' HUP INT TERM
for i in $(seq 1 60); do
    kill -0 "$pid" || { tail qa.log; exit 1; }
    if test -s admin-initial-password && curl -fsS http://127.0.0.1:18707/api/games >games.json 2>/dev/null; then break; fi
    sleep 1
done
python3 -c 'import json;assert len(json.load(open("games.json"))["games"])==2'
echo 'Player: http://127.0.0.1:18707/   Admin: http://127.0.0.1:18707/admin/'
echo 'Temporary admin password for this disposable test database only:'
cat admin-initial-password
echo 'Check login, rooms, 3:4 covers, rules, bot match, history and both admin trials.'
echo 'Type PASS only after browser acceptance. Anything else cancels the build.'
read -r answer
test "$answer" = PASS || exit 2
stop_qa
trap - EXIT HUP INT TERM
cd ..
bash build.sh
python3 -B tools/test_game_package.py dist/gameplane-PLATFORM_VERSION
cd dist
tar -tzf gameplane-PLATFORM_VERSION.tar.gz >contents.txt
grep -Fxq 'gameplane-PLATFORM_VERSION/gameplane-run' contents.txt
sha256sum gameplane-PLATFORM_VERSION.tar.gz >gameplane-PLATFORM_VERSION.tar.gz.sha256
'@
    $command=$script.Replace("`r","").Replace("PLATFORM_VERSION",$version).Replace("WORK",$dir).Replace("HASH",$hash)
    ssh -o BatchMode=yes -o ExitOnForwardFailure=yes -L 127.0.0.1:18707:127.0.0.1:18707 game-plane-vm $command
    if($LASTEXITCODE){throw 'Verification or build incomplete; package was not downloaded'}
    scp -o BatchMode=yes "game-plane-vm:${dir}/dist/$name" "game-plane-vm:${dir}/dist/$name.sha256" "$stage/"
    if($LASTEXITCODE){throw 'Download failed'}
    $actual=(Get-FileHash -LiteralPath "$stage/$name").Hash.ToLower()
    if((Get-Content -LiteralPath "$stage/$name.sha256" -Raw).Trim() -ne "$actual  $name"){throw 'Checksum mismatch'}
    Move-Item -LiteralPath "$stage/$name" -Destination "$dist/$name"
    Move-Item -LiteralPath "$stage/$name.sha256" -Destination "$dist/$name.sha256"
    Write-Output "Verified dist/$name $actual"
} finally {
    try {
        if($stage -and (Test-Path -LiteralPath $stage)){
            foreach($file in 'source.tgz',$name,"$name.sha256"){
                $path=Join-Path $stage $file
                if(Test-Path -LiteralPath $path -PathType Leaf){Remove-Item -LiteralPath $path -Force}
            }
            [IO.Directory]::Delete($stage,$false)
        }
    } catch {Write-Warning "Local cleanup incomplete: $stage ($_)"}
    Pop-Location
    if($dir -and $dir -cmatch '\A/tmp/gameplane07\.[A-Za-z0-9]{8}\z'){
        try {
            ssh -o BatchMode=yes -o ConnectTimeout=8 game-plane-vm "test ! -L '$dir' && rm -rf -- '$dir' && test ! -e '$dir'"
            if($LASTEXITCODE){throw 'VM cleanup failed'}
        } catch {Write-Warning "Check VM temporary directory: $dir ($_)"}
    }
}
