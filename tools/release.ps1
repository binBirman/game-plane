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
$release = "https://github.com/binBirman/game-plane/releases/tag/$tag"
$workflow = 'https://github.com/binBirman/game-plane/actions/workflows/release.yml'
# The runner checks main's CI with its own authenticated token before building.
$branch = "release/$tag"
git push origin "HEAD:refs/heads/$branch"
if ($LASTEXITCODE) { throw 'Cannot start release' }
Write-Host "Watching $tag on GitHub Actions..."
$deadline = (Get-Date).AddMinutes(45)
$nextApi = Get-Date
do {
    Start-Sleep -Seconds 45
    if ((Get-Date) -ge $nextApi) {
        try {
            $runs = (Invoke-RestMethod "$api/workflows/release.yml/runs?head_sha=$sha&per_page=10" -TimeoutSec 15).workflow_runs
            $run = $runs | Where-Object { $_.head_branch -eq $branch } | Select-Object -First 1
        } catch {
            Write-Warning "Status API unavailable. Checking the release page instead. $workflow"
            $nextApi = (Get-Date).AddMinutes(10)
            $run = $null
        }
        if ($run) {
            Write-Host "$($run.html_url) $($run.status)"
            if ($run.status -ne 'completed') { continue }
            if ($run.conclusion -ne 'success') { throw "Review release checks: $($run.html_url)" }
        }
    }
    try {
        $page = Invoke-WebRequest -UseBasicParsing -Method Head -Uri $release -TimeoutSec 15
        if ($page.StatusCode -eq 200) {
            Write-Host "Published $release"
            exit 0
        }
    } catch {
        Write-Host "Not yet confirmed. $workflow"
    }
} while ((Get-Date) -lt $deadline)
Write-Warning "Monitoring timed out. Check $workflow before retrying."
exit 2
