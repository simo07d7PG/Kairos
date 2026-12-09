# Starts the built Kairos.exe, checks that it serves and shows a window, takes screenshots,
# closes it gracefully, and checks the log. Everything it captures goes to $Work for upload.
param(
    [string]$Exe = 'dist\Kairos.exe',
    # The per-user setup program. When given, an install phase runs after the launch phases:
    # silent install, launch of the installed app, silent uninstall.
    [string]$Installer = '',
    [string]$Work = (Join-Path $env:RUNNER_TEMP 'kairos-smoke')
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Invoke-Tool: every program that must run to completion gets a timeout and is killed on expiry.
. (Join-Path $PSScriptRoot 'ci-common.ps1')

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

function ApiGet([string]$path) {
    Invoke-RestMethod "http://127.0.0.1:$script:port$path" -TimeoutSec 30 -Headers @{ Authorization = "Bearer $script:token" }
}

function ApiSend([string]$method, [string]$path, $body = $null) {
    $request = @{ Uri = "http://127.0.0.1:$script:port$path"; Method = $method; SkipHttpErrorCheck = $true; TimeoutSec = 30
               Headers = @{ Authorization = "Bearer $script:token" } }
    if ($null -ne $body) { $request.Body = ($body | ConvertTo-Json -Compress); $request.ContentType = 'application/json' }
    Invoke-WebRequest @request
}

function WaitHealthy($process, [int]$seconds) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if ($process.HasExited) { Fail "Kairos.exe exited early with code $($process.ExitCode)" }
        try { return Invoke-RestMethod "http://127.0.0.1:$script:port/healthz" -TimeoutSec 2 } catch { Start-Sleep -Milliseconds 500 }
    }
    Fail "http://127.0.0.1:$script:port/healthz did not answer within $seconds s"
}

function LogText {
    if (Test-Path $logs) { (Get-ChildItem $logs -File | ForEach-Object { Get-Content $_.FullName -Raw }) -join "`n" } else { '' }
}

# Ends the app through the quit endpoint and checks that it leaves cleanly.
function QuitAndCheck($process, [string]$label) {
    $answer = ApiSend 'POST' '/api/app/quit'
    if ($answer.StatusCode -ne 202) { Fail "${label}: /api/app/quit returned $($answer.StatusCode), expected 202" }
    if (-not $process.WaitForExit(20000)) { Fail "${label}: Kairos.exe did not exit within 20 s after the quit request (killed)" }
    if ($process.ExitCode -ne 0) { Fail "${label}: Kairos.exe exited with code $($process.ExitCode), expected 0" }
    Note "${label}: exited with code 0 after the quit request"
    $logText = LogText
    if ($logText -notmatch 'kairos app stopped') { Fail "${label}: the log has no 'kairos app stopped' line" }
    if ($logText -match 'did not stop cleanly') { Fail "${label}: the log reports 'server did not stop cleanly'" }
    # The app's and the server's time limits end a stuck shutdown; in CI they must never be needed.
    if ($logText -match 'did not stop in time') { Fail "${label}: the server did not stop within the app's limit" }
    if ($logText -match 'still open after the shutdown signal') { Fail "${label}: a request held up the server's shutdown" }
}

# Top-level windows of a process, through Win32. Process.MainWindowHandle is not reliable here: it
# can point at a hidden helper window such as the one tauri-plugin-single-instance creates.
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class KairosWin
{
    private delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    private struct Rect { public int Left, Top, Right, Bottom; }

    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc proc, IntPtr lParam);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

    public static string[] List(int processId)
    {
        var found = new List<string>();
        EnumWindows(delegate (IntPtr hwnd, IntPtr lParam)
        {
            uint pid;
            GetWindowThreadProcessId(hwnd, out pid);
            if (pid != (uint)processId) return true;
            var title = new StringBuilder(512);
            GetWindowText(hwnd, title, title.Capacity);
            var cls = new StringBuilder(256);
            GetClassName(hwnd, cls, cls.Capacity);
            Rect r;
            GetWindowRect(hwnd, out r);
            found.Add(string.Join("\t", new string[] {
                hwnd.ToInt64().ToString(), IsWindowVisible(hwnd) ? "1" : "0", cls.ToString(),
                title.ToString(), (r.Right - r.Left).ToString(), (r.Bottom - r.Top).ToString() }));
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }

    public static bool Close(long hwnd)
    {
        return PostMessage(new IntPtr(hwnd), 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
'@

# Every top-level window owned by the process, as objects.
function TopWindows([int]$processId) {
    foreach ($line in [KairosWin]::List($processId)) {
        $f = $line -split "`t"
        [pscustomobject]@{ Handle = [int64]$f[0]; Visible = ($f[1] -eq '1'); Class = $f[2]
                           Title = $f[3]; Width = [int]$f[4]; Height = [int]$f[5] }
    }
}

# The app's main window: owned by the process, visible, titled exactly 'Kairos', not tiny.
# Returns the window object or $null.
function VisibleWindow($process) {
    TopWindows $process.Id |
        Where-Object { $_.Visible -and $_.Title -ceq 'Kairos' -and $_.Width -ge 200 -and $_.Height -ge 150 } |
        Select-Object -First 1
}

function DescribeWindows($process) {
    $rows = @(TopWindows $process.Id)
    if ($rows.Count -eq 0) { return '  (the process owns no top-level windows)' }
    ($rows | ForEach-Object {
        "  handle=$($_.Handle) visible=$($_.Visible) class='$($_.Class)' title='$($_.Title)' size=$($_.Width)x$($_.Height)"
    }) -join "`n"
}

$app = $null
$script:started = @()

# Starts a program that keeps running (the app, a second launch). Every one is remembered so that
# Fail can end it. Programs that must finish go through Invoke-Tool instead.
function StartApp([string]$path, [string[]]$arguments = @()) {
    $start = @{ FilePath = $path; PassThru = $true }
    if ($arguments.Count -gt 0) { $start.ArgumentList = $arguments }
    $process = Start-Process @start
    $null = $process.Handle
    $script:started += $process
    return $process
}

function Fail([string]$message) {
    Note "FAILED: $message"
    Write-Host "::error::Windows smoke check failed: $message"
    Capture 'failure'
    Write-Host '--- Kairos processes at the time of the failure ---'
    Get-Process -Name 'Kairos*' -ErrorAction SilentlyContinue |
        Format-Table Id, ProcessName, Path, MainWindowHandle, MainWindowTitle -AutoSize | Out-String -Width 300 | Write-Host
    if ($app -and -not $app.HasExited) {
        Write-Host "--- top-level windows of pid $($app.Id) ---"
        Write-Host (DescribeWindows $app)
    }
    foreach ($p in $script:started) {
        if (-not $p.HasExited) { Write-Host "killing pid $($p.Id)"; Stop-ProcessTree $p.Id }
    }
    # Anything else that is called Kairos (for instance a copy the installer launched) as well.
    Get-Process -Name 'Kairos*' -ErrorAction SilentlyContinue | ForEach-Object {
        Write-Host "killing leftover $($_.ProcessName) pid $($_.Id) ($($_.Path))"
        Stop-ProcessTree $_.Id
    }
    ShowLogs
    Write-Host '--- autostart registry values ---'
    foreach ($key in 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Run') {
        Write-Host "$key : $((Get-ItemProperty $key -ErrorAction SilentlyContinue | Out-String).Trim())"
    }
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
    $exePath = (Resolve-Path $Exe).Path
    Remove-Item Env:ANTHROPIC_API_KEY -ErrorAction SilentlyContinue

    # Each launch gets its own data folder (and so its own log), so a log line from an earlier
    # launch cannot satisfy a later check. Single quotes keep Windows backslashes literal in TOML.
    function UseFreshData([string]$name, [string]$extra = '') {
        $script:data = Join-Path $Work $name
        $script:logs = Join-Path $script:data 'logs'
        New-Item -ItemType Directory -Force $script:data | Out-Null
        $config = Join-Path $Work "$name.toml"
        Set-Content -Path $config -Encoding utf8 -Value @"
[paths]
data_dir = '$($script:data)'

[tools]
desktop = false

[mcp]
windows_registry = false
$extra
"@
        $env:KAIROS_CONFIG = $config
        $script:appToken = (1..4 | ForEach-Object { [guid]::NewGuid().ToString('N') }) -join ''
        $env:KAIROS_APP_TOKEN = $script:appToken
    }

    # The app keeps its access token in memory only. The script chooses it (KAIROS_APP_TOKEN, honored
    # for tests and CI) instead of reading a file, and checks that no token file was written.
    function ReadToken {
        $tokenFile = Join-Path $script:data 'server-token'
        if (Test-Path $tokenFile) { Fail "the app wrote an access token file at $tokenFile" }
        $script:token = $script:appToken
    }

    # The command-line tool shipped next to the app reports the same version.
    $cliPath = Join-Path (Split-Path $exePath) 'kairos-cli.exe'
    $zipCliHash = $null
    if (Test-Path $cliPath) {
        Note "zip kairos-cli: $(Describe-File $cliPath)"
        Note "zip app: $(Describe-File $exePath)"
        $zipCliHash = Get-FileSha256 $cliPath
        if ($zipCliHash -eq (Get-FileSha256 $exePath)) { Fail "$cliPath is byte-identical to $exePath (one program under two names)" }
        $problem = Test-KairosCli $cliPath $version
        if ($problem) { Fail $problem }
        Note 'zip kairos-cli --version printed the CLI version line and exited'
    }

    # ---- (a) visible launch: the existing checks, ended through the quit endpoint ----
    UseFreshData 'data'
    $app = StartApp $exePath
    Note "started pid $($app.Id)"
    $health = WaitHealthy $app 60
    Note "healthz: $($health | ConvertTo-Json -Compress)"

    ReadToken
    $denied = Invoke-WebRequest "http://127.0.0.1:$port/api/info" -SkipHttpErrorCheck -TimeoutSec 30
    if ($denied.StatusCode -ne 401) { Fail "/api/info without a token returned $($denied.StatusCode), expected 401" }
    $info = ApiGet '/api/info'
    Note "info: version=$($info.version) model=$($info.model) api_key=$($info.api_key) desktop=$($info.desktop)"
    if ($info.version -ne $version) { Fail "version is '$($info.version)', expected '$version'" }
    if ($info.api_key -ne $false) { Fail "api_key is '$($info.api_key)', expected false" }
    if (-not $info.commit -or -not $info.build_date) { Fail "info lacks the build commit or date: commit='$($info.commit)' build_date='$($info.build_date)'" }
    if ($info.build_date -notmatch '^\d{4}-\d{2}-\d{2}$') { Fail "build_date '$($info.build_date)' is not YYYY-MM-DD" }
    Note "build: commit=$($info.commit) date=$($info.build_date)"
    $thread = ApiGet '/api/thread'
    if ($null -eq $thread.entries -or $thread.has_more -ne $false) { Fail "/api/thread is not an empty first page: $($thread | ConvertTo-Json -Compress -Depth 4)" }
    $state = ApiGet '/api/thread/state'
    if ($state.desk.busy -ne $false -or @($state.jobs).Count -ne 0) { Fail "a fresh app reports work in progress: $($state | ConvertTo-Json -Compress -Depth 4)" }
    Note "thread: $(@($thread.entries).Count) entries, desk idle, no jobs"
    if ($info.security.token.mode -ne 'memory' -or $info.security.token.env_override -ne $true) {
        Fail "security.token is '$($info.security.token | ConvertTo-Json -Compress)', expected memory mode with the environment override"
    }
    if ($info.security.token.guard -ne $false) { Fail 'the app reports a guard secret; only kairos serve has one' }
    Note "security: $($info.security | ConvertTo-Json -Compress -Depth 5)"
    Note "app: $($info.app | ConvertTo-Json -Compress)"
    if ($info.app.host -ne 'desktop') { Fail "app.host is '$($info.app.host)', expected 'desktop'" }
    foreach ($feature in 'quick_entry', 'quit', 'autostart', 'native_notifications', 'screen_indicator') {
        if ($info.app.$feature -ne $true) { Fail "app.$feature is '$($info.app.$feature)', expected true on Windows" }
    }
    if (-not $info.app.shortcut_active -and -not $info.app.shortcut_error) {
        Fail 'the quick-entry shortcut is neither registered nor explained by an error'
    }
    # Start with Windows is on by default (v2 WP5): a fresh start registers it without an error.
    if ($info.app.autostart_error) { Fail "a fresh start reported an autostart error: $($info.app.autostart_error)" }
    Note "quick-entry shortcut: active=$($info.app.shortcut_active) error='$($info.app.shortcut_error)'"
    # Updates: supported only when CI built the app with the TAURI_UPDATER_PUBKEY variable. The
    # automatic check runs a minute after the start and must never hold up a quit; nothing here
    # depends on its outcome (no release yet, network), only on the endpoint answering.
    $update = ApiGet '/api/app/update'
    if ($null -eq $update.supported -or -not $update.state) { Fail "/api/app/update is incomplete: $($update | ConvertTo-Json -Compress)" }
    if ($update.current -ne $info.version) { Fail "/api/app/update reports version '$($update.current)', expected '$($info.version)'" }
    $keyBuilt = -not [string]::IsNullOrWhiteSpace($env:KAIROS_UPDATER_PUBKEY)
    if ($update.supported -ne $keyBuilt) { Fail "update supported=$($update.supported), but the update key was $(if ($keyBuilt) { 'set' } else { 'not set' }) for the build" }
    Note "update: $($update | ConvertTo-Json -Compress)"

    # Toasts need the AppUserModelID registered; the app does it at start.
    $aumid = 'HKCU:\Software\Classes\AppUserModelId\dev.kairos.app'
    if ((Get-ItemProperty $aumid -ErrorAction SilentlyContinue).DisplayName -ne 'Kairos') {
        Fail "the toast identity is not registered at $aumid"
    }
    $toast = ApiSend 'POST' '/api/app/test-notification'
    if ($toast.StatusCode -ne 204) { Fail "/api/app/test-notification returned $($toast.StatusCode): $($toast.Content)" }
    Note 'test notification accepted (whether Windows displays it cannot be checked here)'

    # Start with Windows: the setting writes the user's Run entry (with --hidden) and removes it.
    # The app writes HKCU only; HKLM is read too so a stray machine-wide entry shows up.
    function AutostartState([string]$label) {
        $text = @()
        foreach ($root in 'HKCU', 'HKLM') {
            $runKey = "${root}:\Software\Microsoft\Windows\CurrentVersion\Run"
            $value = (Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Kairos
            $approvedKey = "${root}:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
            $approved = (Get-ItemProperty $approvedKey -ErrorAction SilentlyContinue).Kairos
            $marker = if ($approved) { ($approved | ForEach-Object { '{0:x2}' -f $_ }) -join ' ' } else { '' }
            $text += "$root Run Kairos='$value' StartupApproved='$marker'"
        }
        $now = (ApiGet '/api/info').app
        Note "autostart ($label): $($text -join '; ') | info autostart_active=$($now.autostart_active) autostart_error='$($now.autostart_error)'"
        return $now
    }

    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $now = AutostartState 'fresh start, on by default'
    $entry = (Get-ItemProperty $run -ErrorAction SilentlyContinue).Kairos
    if (-not $entry -or $entry -notlike '*--hidden*') { Fail "a fresh start did not register the HKCU Run entry with --hidden (autostart is on by default): '$entry'" }
    if ($now.autostart_active -ne $true) { Fail 'info.app.autostart_active is not true on a fresh start (on by default)' }
    # The off switch removes it; turning it on again brings it back.
    $saved = ApiSend 'PUT' '/api/config' @{ values = @{ 'app.autostart' = $false } }
    if ($saved.StatusCode -ne 200) { Fail "disabling app.autostart returned $($saved.StatusCode): $($saved.Content)" }
    $now = AutostartState 'switched off'
    if ((Get-ItemProperty $run -ErrorAction SilentlyContinue).Kairos) { Fail 'the Run entry is still there after switching autostart off' }
    $saved = ApiSend 'PUT' '/api/config' @{ values = @{ 'app.autostart' = $true } }
    if ($saved.StatusCode -ne 200) { Fail "enabling app.autostart returned $($saved.StatusCode): $($saved.Content)" }
    $now = AutostartState 'enabled'
    if ($now.autostart_error) { Fail "enabling autostart reported an error: $($now.autostart_error)" }
    $entry = (Get-ItemProperty $run -ErrorAction SilentlyContinue).Kairos
    if (-not $entry -or $entry -notlike '*--hidden*') { Fail "the HKCU Run entry is missing or lacks --hidden: '$entry'" }
    if (-not $entry.Contains($exePath)) { Fail "the Run entry does not point at $exePath : '$entry'" }
    if ($now.autostart_active -ne $true) { Fail 'info.app.autostart_active is not true after enabling' }
    $saved = ApiSend 'PUT' '/api/config' @{ values = @{ 'app.autostart' = $false } }
    if ($saved.StatusCode -ne 200) { Fail "disabling app.autostart returned $($saved.StatusCode): $($saved.Content)" }
    $now = AutostartState 'disabled'
    if ($now.autostart_error) { Fail "disabling autostart reported an error: $($now.autostart_error)" }
    if ((Get-ItemProperty $run -ErrorAction SilentlyContinue).Kairos) { Fail 'the Run entry is still there after disabling autostart' }
    if ($now.autostart_active -ne $false) { Fail 'info.app.autostart_active is not false after disabling' }
    Note 'autostart: on by default at a fresh start, switched off, on again, and off'

    # Give the web view time to load the page.
    Start-Sleep -Seconds 5
    Capture 'after-start'

    $window = $null
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        $app.Refresh()
        if ($app.HasExited) { Fail "Kairos.exe exited with code $($app.ExitCode) while showing its window" }
        $window = VisibleWindow $app
        if ($window) { break }
        Start-Sleep -Milliseconds 500
    }
    if (-not $window) { Fail "Kairos.exe has no visible main window titled 'Kairos'. Windows:`n$(DescribeWindows $app)" }
    Note "main window: handle=$($window.Handle) class='$($window.Class)' title='$($window.Title)' size=$($window.Width)x$($window.Height)"
    Start-Sleep -Seconds 3
    Capture 'before-close'

    QuitAndCheck $app 'visible launch'
    Note 'PASS: started, served, showed a window, and stopped cleanly through the quit endpoint'

    # ---- (b) hidden launch: tray, second launch, close to tray, quit ----
    # Autostart is switched off in this data folder: the off switch holds from the start.
    UseFreshData 'data-hidden' "[app]`nautostart = false"
    $app = StartApp $exePath @('--hidden')
    Note "started hidden, pid $($app.Id)"
    $health = WaitHealthy $app 60
    ReadToken
    if ((ApiGet '/api/info').app.tray -ne $true) { Fail 'the tray icon was not created (app.tray is not true), so a hidden start cannot be undone' }
    if ((Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -ErrorAction SilentlyContinue).Kairos) { Fail 'a start with autostart = false left a Run entry' }
    Start-Sleep -Seconds 5
    $app.Refresh()
    if ($app.HasExited) { Fail "the hidden app exited with code $($app.ExitCode)" }
    if (VisibleWindow $app) { Fail "the main window is visible after a --hidden start. Windows:`n$(DescribeWindows $app)" }
    Note 'hidden start: the server answers and no window is visible'
    Capture 'hidden-start'

    # A second launch brings the existing window forward and exits itself.
    $second = StartApp $exePath
    if (-not $second.WaitForExit(30000)) {
        Stop-Process -Id $second.Id -Force -ErrorAction SilentlyContinue
        Fail 'the second launch did not exit within 30 s'
    }
    Note "second launch exited with code $($second.ExitCode)"
    $window = $null
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline -and -not $window) {
        if ($app.HasExited) { Fail "the first instance exited with code $($app.ExitCode) after a second launch" }
        $window = VisibleWindow $app
        if (-not $window) { Start-Sleep -Milliseconds 500 }
    }
    if (-not $window) { Fail "the main window did not become visible after a second launch. Windows:`n$(DescribeWindows $app)" }
    Note "second launch showed the window: handle=$($window.Handle) class='$($window.Class)' title='$($window.Title)' size=$($window.Width)x$($window.Height)"
    Start-Sleep -Seconds 3
    Capture 'second-launch-window'

    # Closing the window hides it; the app and its server keep running.
    if (-not [KairosWin]::Close($window.Handle)) { Fail "could not post WM_CLOSE to window $($window.Handle)" }
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and (VisibleWindow $app)) { Start-Sleep -Milliseconds 500 }
    Start-Sleep -Seconds 2
    $app.Refresh()
    if ($app.HasExited) { Fail "closing the window ended the process (exit code $($app.ExitCode)); it should stay in the tray" }
    if (VisibleWindow $app) { Fail "the window is still visible after it was closed. Windows:`n$(DescribeWindows $app)" }
    try { $still = Invoke-RestMethod "http://127.0.0.1:$port/healthz" -TimeoutSec 5 } catch { Fail "the server stopped answering after the window was closed: $_" }
    Note 'closed the window: the process stays alive, no window is visible, the server still answers'
    Capture 'after-close-to-tray'

    QuitAndCheck $app 'hidden launch'
    Note 'PASS: hidden start, second launch shows the window, close hides to the tray, quit exits cleanly'

    # ---- (c) the screen-control banner must not appear in screenshots ----
    UseFreshData 'data-banner' "[app]`nautostart = false"
    $env:KAIROS_SELFTEST_INDICATOR = '1'
    $app = StartApp $exePath @('--hidden')
    Remove-Item Env:KAIROS_SELFTEST_INDICATOR -ErrorAction SilentlyContinue
    $health = WaitHealthy $app 60
    ReadToken
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline -and (LogText) -notmatch 'screen-control banner shown, excluded from screen capture') {
        if ($app.HasExited) { Fail "the app exited with code $($app.ExitCode) while the banner was being shown" }
        if ((LogText) -match 'banner.*not shown') { break }
        Start-Sleep -Milliseconds 500
    }
    if ((LogText) -notmatch 'screen-control banner shown, excluded from screen capture') {
        Fail 'the screen-control banner was not shown with capture exclusion confirmed (see the log)'
    }
    Start-Sleep -Seconds 1
    Note 'banner shown; its window is excluded from screen capture (read back from the system)'
    # The screenshot below is taken with the banner on screen; it must not contain the banner.
    Capture 'banner-excluded'
    QuitAndCheck $app 'banner launch'
    Note 'PASS: the banner is shown and excluded from capture'

    # ---- (d) install, run the installed app, uninstall ----
    if ($Installer) {
        $setup = (Resolve-Path $Installer).Path
        $uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Kairos'
        $startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
        $defaultData = Join-Path $env:LOCALAPPDATA 'Kairos'
        $expectedDir = Join-Path $env:LOCALAPPDATA 'Programs\Kairos'
        $aumidKey = 'HKCU:\Software\Classes\AppUserModelId\dev.kairos.app'
        $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
        Note "installer: $setup ($((Get-Item $setup).Length) bytes)"

        function Shortcuts { Get-ChildItem $startMenu -Filter 'Kairos*.lnk' -Recurse -ErrorAction SilentlyContinue }
        function ShortcutTarget($lnk) { (New-Object -ComObject WScript.Shell).CreateShortcut($lnk.FullName).TargetPath }
        function DescribeInstall {
            Note '--- install diagnostics ---'
            Note "uninstall entry ($uninstallKey): $((Get-ItemProperty $uninstallKey -ErrorAction SilentlyContinue | Out-String).Trim())"
            foreach ($dir in $expectedDir, $defaultData) {
                if (Test-Path $dir) { Note "listing of ${dir}:`n$((Get-ChildItem $dir -Force | Format-Table Name, Length, LastWriteTime -AutoSize | Out-String).Trim())" }
                else { Note "$dir does not exist" }
            }
            $lnks = @(Shortcuts)
            if ($lnks.Count -eq 0) { Note "no Kairos shortcut under $startMenu" }
            foreach ($lnk in $lnks) { Note "shortcut: $($lnk.FullName) -> $(ShortcutTarget $lnk)" }
            Note "toast identity ($aumidKey): $((Get-ItemProperty $aumidKey -ErrorAction SilentlyContinue | Out-String).Trim())"
            Note "Run entry: '$((Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Kairos)'"
        }

        # A file in the default data folder: the program must not be installed into that folder,
        # and installing and uninstalling must leave it alone.
        New-Item -ItemType Directory -Force $defaultData | Out-Null
        $marker = Join-Path $defaultData 'installer-test-keep-me.txt'
        Set-Content -Path $marker -Value 'user data'
        # A stale autostart entry, as left by the zip copy: the installed app must repoint it.
        Set-ItemProperty -Path $runKey -Name 'Kairos' -Value '"C:\old-zip-copy\Kairos.exe" --hidden'

        $install = Invoke-Tool $setup @('/S') 300
        if ($install.TimedOut) { DescribeInstall; Fail 'the installer did not finish within 300 s (killed)' }
        Note "installer exit code: $($install.ExitCode)"
        if ($install.Output -or $install.Error) { Note "installer output: $($install.Output) $($install.Error)" }
        DescribeInstall
        if ($install.ExitCode -ne 0) { Fail "the installer exited with code $($install.ExitCode)" }
        # A silent install must not leave a running app behind: the launch below has to be the
        # first instance, or it would hand over to that one and exit.
        $running = @(Get-Process -Name 'Kairos*' -ErrorAction SilentlyContinue)
        foreach ($p in $running) {
            Note "the installer left a process running: $($p.ProcessName) pid $($p.Id) ($($p.Path)); ending it"
            Stop-ProcessTree $p.Id
        }
        if ($running.Count -gt 0) { Start-Sleep -Seconds 2 }

        $entry = Get-ItemProperty $uninstallKey -ErrorAction SilentlyContinue
        if (-not $entry) { Fail "no uninstall entry at $uninstallKey (the app would not appear in Windows settings)" }
        if ($entry.DisplayName -ne 'Kairos') { Fail "uninstall entry DisplayName is '$($entry.DisplayName)', expected 'Kairos'" }
        if ($entry.DisplayVersion -ne $version) { Fail "uninstall entry DisplayVersion is '$($entry.DisplayVersion)', expected '$version'" }
        if (-not $entry.UninstallString) { Fail 'the uninstall entry has no UninstallString' }
        $installDir = ([string]$entry.InstallLocation).Trim('"').TrimEnd('\')
        if (-not $installDir) { $installDir = Split-Path ($entry.UninstallString.Trim('"')) }
        Note "install directory: $installDir"
        if ($installDir -ne $expectedDir) { Fail "installed into '$installDir', expected '$expectedDir' (per-user, not the data folder)" }
        $installedExe = Join-Path $installDir 'Kairos.exe'
        if (-not (Test-Path $installedExe)) { Fail "the installed program is missing: $installedExe" }
        if (Test-Path (Join-Path $defaultData 'Kairos.exe')) { Fail "the program was installed into the data folder $defaultData" }
        $installedCli = Join-Path $installDir 'kairos-cli.exe'
        if (-not (Test-Path $installedCli)) { Fail "the command-line tool was not installed: $installedCli" }
        Note "installed app: $(Describe-File $installedExe)"
        Note "installed kairos-cli: $(Describe-File $installedCli)"
        $installedCliHash = Get-FileSha256 $installedCli
        if ($installedCliHash -eq (Get-FileSha256 $installedExe)) {
            Fail "the installed kairos-cli.exe is byte-identical to Kairos.exe (the bundle took the app for the CLI)"
        }
        if ($zipCliHash -and $installedCliHash -ne $zipCliHash) {
            Fail "the installed kairos-cli.exe differs from the CLI in the zip build ($installedCliHash vs $zipCliHash)"
        }
        $problem = Test-KairosCli $installedCli $version
        if ($problem) { Fail "installed: $problem" }
        Note 'installed kairos-cli --version printed the CLI version line and exited'
        $lnk = Shortcuts | Select-Object -First 1
        if (-not $lnk) { Fail "no Start menu shortcut for Kairos under $startMenu" }
        if ((ShortcutTarget $lnk) -ne $installedExe) { Fail "the Start menu shortcut targets '$(ShortcutTarget $lnk)', expected '$installedExe'" }
        $shortcutPath = $lnk.FullName
        Note "Start menu shortcut: $shortcutPath -> $installedExe"
        if (-not (Test-Path $marker)) { Fail 'the installer removed a file from the data folder' }
        Note 'PASS: installed for the current user (no administrator rights), shortcut and uninstall entry present'

        # Start the installed app with the same checks as the visible launch.
        UseFreshData 'data-installed' "[app]`nautostart = true"
        $installedData = $script:data
        Set-Content -Path (Join-Path $installedData 'keep-me.txt') -Value 'user data'
        $app = StartApp $installedExe
        Note "started the installed app, pid $($app.Id)"
        $health = WaitHealthy $app 60
        Note "installed healthz: $($health | ConvertTo-Json -Compress)"
        ReadToken
        $info = ApiGet '/api/info'
        Note "installed info: version=$($info.version) commit=$($info.commit) build_date=$($info.build_date)"
        if ($info.version -ne $version) { Fail "installed app version is '$($info.version)', expected '$version'" }
        if (-not $info.commit -or -not $info.build_date) { Fail 'the installed app reports no build commit or date' }
        if ($info.app.host -ne 'desktop') { Fail "installed app.host is '$($info.app.host)', expected 'desktop'" }
        $toastName = (Get-ItemProperty $aumidKey -ErrorAction SilentlyContinue).DisplayName
        if ($toastName -ne 'Kairos') { Fail "the installed app did not register its toast identity at $aumidKey" }

        # The autostart entry that pointed at the old copy now names the installed program.
        $runValue = (Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Kairos
        Note "Run entry after start: '$runValue'"
        if (-not $runValue -or -not $runValue.Contains($installedExe) -or $runValue -notlike '*--hidden*') {
            Fail "the autostart entry was not repointed at the installed program: '$runValue'"
        }

        $window = $null
        $deadline = (Get-Date).AddSeconds(30)
        while ((Get-Date) -lt $deadline) {
            $app.Refresh()
            if ($app.HasExited) { Fail "the installed app exited with code $($app.ExitCode) while showing its window" }
            $window = VisibleWindow $app
            if ($window) { break }
            Start-Sleep -Milliseconds 500
        }
        if (-not $window) { Fail "the installed app has no visible main window titled 'Kairos'. Windows:`n$(DescribeWindows $app)" }
        Note "installed main window: handle=$($window.Handle) class='$($window.Class)' title='$($window.Title)' size=$($window.Width)x$($window.Height)"
        Start-Sleep -Seconds 3
        Capture 'installed-window'

        # The zip copy against the same data folder is a second instance: it must hand over and exit.
        $second = StartApp $exePath
        if (-not $second.WaitForExit(30000)) {
            Stop-Process -Id $second.Id -Force -ErrorAction SilentlyContinue
            Fail 'the zip copy did not exit within 30 s while the installed app was running (not single-instance across copies)'
        }
        Note "zip copy started next to the installed app exited with code $($second.ExitCode)"
        $app.Refresh()
        if ($app.HasExited) { Fail "the installed app exited after the zip copy was started (code $($app.ExitCode))" }
        try { $still = Invoke-RestMethod "http://127.0.0.1:$port/healthz" -TimeoutSec 5 } catch { Fail "the installed app stopped answering after the zip copy was started: $_" }

        QuitAndCheck $app 'installed launch'
        Note 'PASS: the installed app started, served, showed a window, was single-instance against the zip copy, and stopped cleanly'

        # Uninstall silently. The NSIS uninstaller may copy itself to TEMP and return at once,
        # so the result is awaited by polling.
        $uninstaller = ([string]$entry.UninstallString).Trim()
        if ($uninstaller.StartsWith('"')) { $uninstaller = $uninstaller.Substring(1, $uninstaller.IndexOf('"', 1) - 1) }
        Note "uninstaller: $uninstaller"
        if (-not (Test-Path $uninstaller)) { Fail "the uninstaller is missing: $uninstaller" }
        $un = Invoke-Tool $uninstaller @('/S') 180
        if ($un.TimedOut) { DescribeInstall; Fail 'the uninstaller did not finish within 180 s (killed)' }
        Note "uninstaller exit code: $($un.ExitCode)"
        if ($un.Output -or $un.Error) { Note "uninstaller output: $($un.Output) $($un.Error)" }
        $deadline = (Get-Date).AddSeconds(90)
        while ((Get-Date) -lt $deadline -and ((Test-Path $uninstallKey) -or (Test-Path $installedExe))) { Start-Sleep -Seconds 1 }
        DescribeInstall
        if ($un.ExitCode -ne 0) { Fail "the uninstaller exited with code $($un.ExitCode)" }
        if (Test-Path $uninstallKey) { Fail 'the uninstall entry is still there after uninstalling' }
        if (Test-Path $installedExe) { Fail "the program is still installed: $installedExe" }
        if (Test-Path $installedCli) { Fail "the command-line tool is still installed: $installedCli" }
        if (Shortcuts) { Fail "a Kairos shortcut is still in the Start menu: $((Shortcuts).FullName -join ', ')" }
        if ((Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Kairos) { Fail 'the autostart entry is still there after uninstalling' }
        if (Test-Path $aumidKey) { Fail 'the toast identity is still registered after uninstalling' }
        # The user's data is never removed.
        if (-not (Test-Path $marker)) { Fail "uninstalling removed a file from the default data folder $defaultData" }
        if (-not (Test-Path (Join-Path $installedData 'keep-me.txt'))) { Fail "uninstalling removed a file from the data folder $installedData" }
        if (-not (Test-Path (Join-Path $installedData 'logs'))) { Fail "uninstalling removed the data folder's logs: $installedData" }
        Remove-Item $marker -Force -ErrorAction SilentlyContinue
        Note 'PASS: uninstalled; program files, shortcut, autostart entry and uninstall entry are gone, user data is untouched'
    } else {
        Note 'install phase skipped (no -Installer given)'
    }
    ShowLogs
} catch {
    Fail ($_ | Out-String)
}
