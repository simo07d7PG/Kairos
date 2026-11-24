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

function ApiGet([string]$path) {
    Invoke-RestMethod "http://127.0.0.1:$script:port$path" -Headers @{ Authorization = "Bearer $script:token" }
}

function ApiSend([string]$method, [string]$path, $body = $null) {
    $request = @{ Uri = "http://127.0.0.1:$script:port$path"; Method = $method; SkipHttpErrorCheck = $true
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
function Fail([string]$message) {
    Note "FAILED: $message"
    Write-Host "::error::Windows smoke check failed: $message"
    Capture 'failure'
    if ($app -and -not $app.HasExited) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
    ShowLogs
    Write-Host '--- Kairos processes ---'
    Get-Process -Name 'Kairos*' -ErrorAction SilentlyContinue |
        Format-Table Id, ProcessName, HasExited, MainWindowHandle, MainWindowTitle -AutoSize | Out-String | Write-Host
    if ($app) {
        Write-Host "--- top-level windows of pid $($app.Id) ---"
        Write-Host (DescribeWindows $app)
    }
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
    function UseFreshData([string]$name) {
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

    # ---- (a) visible launch: the existing checks, ended through the quit endpoint ----
    UseFreshData 'data'
    $app = Start-Process -FilePath $exePath -PassThru
    Note "started pid $($app.Id)"
    $health = WaitHealthy $app 60
    Note "healthz: $($health | ConvertTo-Json -Compress)"

    ReadToken
    $denied = Invoke-WebRequest "http://127.0.0.1:$port/api/info" -SkipHttpErrorCheck
    if ($denied.StatusCode -ne 401) { Fail "/api/info without a token returned $($denied.StatusCode), expected 401" }
    $info = ApiGet '/api/info'
    Note "info: version=$($info.version) model=$($info.model) api_key=$($info.api_key) desktop=$($info.desktop)"
    if ($info.version -ne $version) { Fail "version is '$($info.version)', expected '$version'" }
    if ($info.api_key -ne $false) { Fail "api_key is '$($info.api_key)', expected false" }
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
    # A fresh start with autostart off must not report an error (nothing to remove is not one).
    if ($info.app.autostart_error) { Fail "a fresh start reported an autostart error: $($info.app.autostart_error)" }
    Note "quick-entry shortcut: active=$($info.app.shortcut_active) error='$($info.app.shortcut_error)'"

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
    Note 'autostart entry added and removed'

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
    UseFreshData 'data-hidden'
    $app = Start-Process -FilePath $exePath -ArgumentList '--hidden' -PassThru
    Note "started hidden, pid $($app.Id)"
    $health = WaitHealthy $app 60
    ReadToken
    if ((ApiGet '/api/info').app.tray -ne $true) { Fail 'the tray icon was not created (app.tray is not true), so a hidden start cannot be undone' }
    Start-Sleep -Seconds 5
    $app.Refresh()
    if ($app.HasExited) { Fail "the hidden app exited with code $($app.ExitCode)" }
    if (VisibleWindow $app) { Fail "the main window is visible after a --hidden start. Windows:`n$(DescribeWindows $app)" }
    Note 'hidden start: the server answers and no window is visible'
    Capture 'hidden-start'

    # A second launch brings the existing window forward and exits itself.
    $second = Start-Process -FilePath $exePath -PassThru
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
    UseFreshData 'data-banner'
    $env:KAIROS_SELFTEST_INDICATOR = '1'
    $app = Start-Process -FilePath $exePath -ArgumentList '--hidden' -PassThru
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
    ShowLogs
} catch {
    Fail ($_ | Out-String)
}
