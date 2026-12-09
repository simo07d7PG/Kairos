# Writes latest.json, the file installed apps read to find a new version (Tauri updater, static
# format), for one signed setup program. Run by .github/workflows/release.yml after `tauri build`.
#
# It also checks what would otherwise only fail on the owner's PC: that the signature names this
# file and this version, and that it was made with the private key belonging to the public key the
# app was built with (TAURI_UPDATER_PUBKEY). A mismatch would ship a release no install can verify.
param(
    [Parameter(Mandatory)] [string]$Setup,
    [Parameter(Mandatory)] [string]$Version,
    [Parameter(Mandatory)] [string]$Tag,
    [Parameter(Mandatory)] [string]$Repository,
    [Parameter(Mandatory)] [string]$PublicKey,
    [string]$Notes = '',
    [Parameter(Mandatory)] [string]$Out
)
$ErrorActionPreference = 'Stop'

function Fail([string]$message) {
    Write-Host "::error::Release manifest: $message"
    exit 1
}

# Text that minisign keeps base64-encoded (the .sig file and the public key).
function Decode-Base64Text([string]$text, [string]$what) {
    try { [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String($text.Trim())) }
    catch { Fail "$what is not valid base64" }
}

# The 8-byte key id inside a minisign key or signature line (after the 2-byte algorithm).
function Get-KeyId([string]$line, [string]$what) {
    try { $bytes = [System.Convert]::FromBase64String($line.Trim()) } catch { Fail "$what has no valid key line" }
    if ($bytes.Length -lt 10) { Fail "$what is too short" }
    ($bytes[2..9] | ForEach-Object { $_.ToString('X2') }) -join ''
}

if ($Version -notmatch '^\d+\.\d+\.\d+$') { Fail "version '$Version' is not x.y.z" }
if (-not (Test-Path $Setup -PathType Leaf)) { Fail "no setup program at $Setup" }
$signatureFile = "$Setup.sig"
if (-not (Test-Path $signatureFile -PathType Leaf)) {
    Fail "no signature at $signatureFile (was bundle.createUpdaterArtifacts on and the key set?)"
}
$name = Split-Path $Setup -Leaf
if ($name -notmatch "_$([regex]::Escape($Version))_") { Fail "$name does not carry version $Version" }

$signature = (Get-Content $signatureFile -Raw).Trim()
$signatureText = Decode-Base64Text $signature 'the signature'
$signatureLines = @($signatureText -split "`r?`n" | Where-Object { $_ -ne '' })
if ($signatureLines.Count -lt 4) { Fail 'the signature does not have the minisign layout' }
$trusted = ($signatureLines | Where-Object { $_ -like 'trusted comment:*' } | Select-Object -First 1)
if (-not $trusted) { Fail 'the signature has no trusted comment' }
$fields = @($trusted.Substring('trusted comment:'.Length).Trim() -split "`t")
if ($fields -notcontains "file:$name") { Fail "the signature is for another file: $trusted" }
# The app requires the signed version to match the announced one (requireSignedVersion).
if ($fields -notcontains "version:$Version") { Fail "the signature does not name version ${Version}: $trusted" }

$keyText = Decode-Base64Text $PublicKey 'TAURI_UPDATER_PUBKEY'
$keyLines = @($keyText -split "`r?`n" | Where-Object { $_ -ne '' })
if ($keyLines.Count -lt 2 -or $keyLines[0] -notlike 'untrusted comment:*') {
    Fail 'TAURI_UPDATER_PUBKEY is not the contents of a .pub file made by `tauri signer generate`'
}
$keyId = Get-KeyId $keyLines[1] 'TAURI_UPDATER_PUBKEY'
$signedBy = Get-KeyId $signatureLines[1] 'the signature'
if ($keyId -ne $signedBy) {
    Fail "TAURI_SIGNING_PRIVATE_KEY (key $signedBy) does not belong to TAURI_UPDATER_PUBKEY (key $keyId)"
}

$url = "https://github.com/$Repository/releases/download/$Tag/$name"
$entry = [ordered]@{ signature = $signature; url = $url }
$manifest = [ordered]@{
    version  = $Version
    notes    = $Notes.Trim()
    pub_date = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd'T'HH:mm:ss'Z'")
    # The app looks for `windows-x86_64-nsis` first, then `windows-x86_64`.
    platforms = [ordered]@{
        'windows-x86_64-nsis' = $entry
        'windows-x86_64'      = $entry
    }
}
$json = $manifest | ConvertTo-Json -Depth 5
# .NET resolves relative paths against its own current folder, not PowerShell's location.
$target = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
[System.IO.File]::WriteAllText($target, $json + "`n", (New-Object System.Text.UTF8Encoding $false))
Write-Host "latest.json for $Version -> $url (signed by key $signedBy)"
