# Runs right after `tauri build`. With mainBinaryName "Kairos", tauri writes the app to
# target\release\Kairos.exe, and Windows file names are case-insensitive: that is the same path as
# the CLI's target\release\kairos.exe. This check makes sure the command-line tool that ships
# (zip and installer) is still the CLI and not a second copy of the GUI app.
param(
    [string]$Dist = 'dist',
    [string]$Release = 'target\release'
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'ci-common.ps1')

function Fail([string]$message) {
    Write-Host "::error::Bundle check failed: $message"
    exit 1
}

$cargo = Get-Content 'Cargo.toml' -Raw
if ($cargo -notmatch '(?m)^version = "([^"]+)"') { Fail 'cannot find the version in Cargo.toml' }
$version = $Matches[1]

$distCli = Join-Path $Dist 'kairos-cli.exe'
$distApp = Join-Path $Dist 'Kairos.exe'
$builtApp = Join-Path $Release 'Kairos.exe'
foreach ($file in $distCli, $distApp, $builtApp) {
    if (-not (Test-Path $file)) { Fail "missing: $file" }
}
Write-Host "dist CLI:   $(Describe-File $distCli)"
Write-Host "dist app:   $(Describe-File $distApp)"
Write-Host "tauri app:  $(Describe-File $builtApp)"

$cliHash = Get-FileSha256 $distCli
if ($cliHash -eq (Get-FileSha256 $distApp)) { Fail "$distCli is byte-identical to $distApp" }
if ($cliHash -eq (Get-FileSha256 $builtApp)) {
    Fail "$distCli is byte-identical to the app built by tauri ($builtApp): the CLI was overwritten"
}

# Every kairos-cli.exe under the release folder (for instance a resource copy that tauri-build
# makes) must be the CLI from dist and nothing else.
$copies = @(Get-ChildItem $Release -Recurse -File -Filter 'kairos-cli.exe' -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -notmatch '\\deps\\' })
foreach ($copy in $copies) {
    Write-Host "bundled CLI copy: $(Describe-File $copy.FullName)"
    if ((Get-FileSha256 $copy.FullName) -ne $cliHash) { Fail "$($copy.FullName) is not the CLI from $distCli" }
}

foreach ($cli in @($distCli) + @($copies | ForEach-Object { $_.FullName })) {
    $problem = Test-KairosCli $cli $version
    if ($problem) { Fail $problem }
    Write-Host "OK: $cli --version printed the CLI version line and exited"
}
Write-Host 'Bundle check passed: the command-line tool and the app are different programs.'
