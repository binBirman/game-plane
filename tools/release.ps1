$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
if ((git branch --show-current) -ne 'main' -or (git status --porcelain)) {
    throw 'Use a clean main branch.'
}
git fetch origin main --tags
if ($LASTEXITCODE) { throw 'Cannot fetch main' }
$sha = git rev-parse HEAD
if ($sha -ne (git rev-parse origin/main)) { throw 'Push or sync main before release.' }
$version = (Get-Content Cargo.toml -Raw | Select-String '(?m)^version = "(\d+\.\d+\.\d+)"').Matches[0].Groups[1].Value
$tag = "v$version"
if (git tag --list $tag) { throw "$tag already exists. Never replace a published tag." }
$api = 'https://api.github.com/repos/binBirman/game-plane/actions'
$check = (Invoke-RestMethod "$api/workflows/ci.yml/runs?branch=main&head_sha=$sha&per_page=1").workflow_runs[0]
if ($check.conclusion -ne 'success') { throw "Wait for main CI to pass: $($check.html_url)" }
$branch = "release/$tag"
git push origin "HEAD:refs/heads/$branch"
if ($LASTEXITCODE) { throw 'Cannot start release' }
Write-Host "Watching $tag on GitHub Actions..."
$deadline = (Get-Date).AddMinutes(45)
do {
    Start-Sleep -Seconds 20
    $runs = (Invoke-RestMethod "$api/workflows/release.yml/runs?head_sha=$sha&per_page=10").workflow_runs
    $run = $runs | Where-Object { $_.head_branch -eq $branch } | Select-Object -First 1
    if ($run) {
        Write-Host "$($run.html_url) $($run.status)"
        if ($run.status -eq 'completed') {
            if ($run.conclusion -ne 'success') { throw 'Review release checks on GitHub Actions.' }
            Write-Host "Published https://github.com/binBirman/game-plane/releases/tag/$tag"
            exit 0
        }
    }
} while ((Get-Date) -lt $deadline)
throw 'Check GitHub Actions for the final result.'
