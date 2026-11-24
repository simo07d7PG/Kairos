# Starts the built Kairos.exe, checks that it serves and shows a window, takes screenshots,
# closes it gracefully, and checks the log. Everything it captures goes to $Work for upload.
param(
    [string]$Exe = 'dist\Kairos.exe',
    [string]$Work = (Join-Path $env:RUNNER_TEMP 'kairos-smoke')
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$data = Join-Path $Work 'data'
$logs = Join-Path $data 'logs'
$shots = Join-Path $Work 'shots'
$summary = Join-Path $Work 'summary.txt'
Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $data, $shots | Out-Null
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

function Note([string]$text) {
    Write-Host $text
    Add-Content -Path $summary -Value $text
}

function Capture([string]$name) {
    try {
        $area = [System.Windows.Forms.SystemInformation]::VirtualScreen
        $bitmap = New-Object System.Drawing.Bitmap $area.Width, $area.Height
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $graphics.CopyFromScreen($area.Left, $area.Top, 0, 0, $bitmap.Size)
        $path = Join-Path $shots "$name.png"
        $bitmap.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
        $graphics.Dispose()
        $bitmap.Dispose()
        Note "screenshot: $name.png ($($area.Width)x$($area.Height))"
    } catch {
        Note "screenshot $name failed: $_"
    }
}

function ShowLogs {
    Write-Host '--- log files ---'
    if (Test-Path $logs) {
        Get-ChildItem $logs -File | ForEach-Object {
            Write-Host "== $($_.FullName)"
            Get-Content $_.FullName -Tail 200
        }
    } else {
        Write-Host "no log folder at $logs"
    }
}

$app = $null
function Fail([string]$message) {
    Note "FAILED: $message"
    Write-Host "::error::Windows smoke check failed: $message"
    Capture 'failure'
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
    ShowLogs
    Write-Host '--- processes with a window ---'
    Get-Process | Where-Object { $_.MainWindowHandle -ne 0 } |
        Format-Table Id, ProcessName, MainWindowTitle -AutoSize | Out-String | Write-Host
    exit 1
}

try {
    # One source of truth: the port and version come from the code.
    $mainRs = Get-Content 'crates\kairos-app\src\main.rs' -Raw
    if ($mainRs -notmatch 'const APP_PORT: u16 = ([\d_]+);') { Fail 'cannot find APP_PORT in main.rs' }
    $port = [int]($Matches[1] -replace '_', '')
    $cargo = Get-Content 'Cargo.toml' -Raw
    if ($cargo -notmatch '(?m)^version = "([^"]+)"') { Fail 'cannot find the version in Cargo.toml' }
    $version = $Matches[1]
    Note "exe=$Exe port=$port expected version=$version"

    # Single quotes keep Windows backslashes literal in TOML.
    $config = Join-Path $Work 'config.toml'
    Set-Content -Path $config -Encoding utf8 -Value @"
[paths]
data_dir = '$data'

[tools]
desktop = false

[mcp]
windows_registry = false
"@
    $env:KAIROS_CONFIG = $config
    Remove-Item Env:ANTHROPIC_API_KEY -ErrorAction SilentlyContinue

    $app = Start-Process -FilePath (Resolve-Path $Exe).Path -PassThru
    Note "started pid $($app.Id)"

    $health = $null
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline -and -not $health) {
        if ($app.HasExited) { Fail "Kairos.exe exited early with code $($app.ExitCode)" }
        try {
            $health = Invoke-RestMethod "http://127.0.0.1:$port/healthz" -TimeoutSec 2
        } catch {
            Start-Sleep -Milliseconds 500
        }
    }
    if (-not $health) { Fail "http://127.0.0.1:$port/healthz did not answer within 60 s" }
    Note "healthz: $($health | ConvertTo-Json -Compress)"

    $tokenFile = Join-Path $data 'server-token'
    if (-not (Test-Path $tokenFile)) { Fail "no token file at $tokenFile" }
    $token = (Get-Content $tokenFile -Raw).Trim()
    $denied = Invoke-WebRequest "http://127.0.0.1:$port/api/info" -SkipHttpErrorCheck
    if ($denied.StatusCode -ne 401) { Fail "/api/info without a token returned $($denied.StatusCode), expected 401" }
    $info = Invoke-RestMethod "http://127.0.0.1:$port/api/info" -Headers @{ Authorization = "Bearer $token" }
    Note "info: version=$($info.version) model=$($info.model) api_key=$($info.api_key) desktop=$($info.desktop)"
    if ($info.version -ne $version) { Fail "version is '$($info.version)', expected '$version'" }
    if ($info.api_key -ne $false) { Fail "api_key is '$($info.api_key)', expected false" }

    # Give the web view time to load the page.
    Start-Sleep -Seconds 5
    Capture 'after-start'

    $window = $null
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        $app.Refresh()
        if ($app.HasExited) { Fail "Kairos.exe exited with code $($app.ExitCode) while showing its window" }
        if ($app.MainWindowHandle -ne 0) { $window = $app.MainWindowHandle; break }
        Start-Sleep -Milliseconds 500
    }
    if (-not $window) { Fail 'Kairos.exe has no visible main window' }
    Note "main window: handle=$window title='$($app.MainWindowTitle)'"
    if ($app.MainWindowTitle -notlike '*Kairos*') { Fail "unexpected window title '$($app.MainWindowTitle)'" }
    Start-Sleep -Seconds 3
    Capture 'before-close'

    [void]$app.CloseMainWindow()
    if (-not $app.WaitForExit(20000)) { Fail 'Kairos.exe did not exit within 20 s after its window was closed (killed)' }
    Note "exited with code $($app.ExitCode)"

    $logText = if (Test-Path $logs) { (Get-ChildItem $logs -File | ForEach-Object { Get-Content $_.FullName -Raw }) -join "`n" } else { '' }
    if ($logText -notmatch 'kairos app stopped') { Fail "the log has no 'kairos app stopped' line" }
    if ($logText -match 'did not stop cleanly') { Fail "the log reports 'server did not stop cleanly'" }
    Note 'PASS: started, served, showed a window, and stopped cleanly'
    ShowLogs
} catch {
    Fail ($_ | Out-String)
}
