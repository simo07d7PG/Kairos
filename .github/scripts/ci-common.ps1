# Helpers shared by the Windows CI scripts (dot-source this file).
#
# Every program the scripts start to wait for goes through Invoke-Tool: it has a timeout and the
# whole process tree is killed when the time runs out. A bare `& program` would block for as long as
# the program lives, which is forever when the "command-line tool" turns out to be a GUI app.

function Stop-ProcessTree([int]$ProcessId) {
    # taskkill /T ends the children too (an installer's helper, a web view host).
    try { & taskkill.exe /T /F /PID $ProcessId 2>&1 | Out-Null } catch { }
    Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue
}

# Runs a program to completion with captured output. Returns TimedOut, ExitCode, Output and Error;
# the caller decides what a timeout or a bad exit code means.
function Invoke-Tool([string]$Path, [string[]]$Arguments = @(), [int]$TimeoutSeconds = 60) {
    $stdout = [System.IO.Path]::GetTempFileName()
    $stderr = [System.IO.Path]::GetTempFileName()
    try {
        $start = @{ FilePath = $Path; PassThru = $true; NoNewWindow = $true
                    RedirectStandardOutput = $stdout; RedirectStandardError = $stderr }
        if ($Arguments.Count -gt 0) { $start.ArgumentList = $Arguments }
        $process = Start-Process @start
        # Reading the handle keeps the exit code available after the process ends.
        $null = $process.Handle
        $finished = $process.WaitForExit($TimeoutSeconds * 1000)
        if (-not $finished) {
            Stop-ProcessTree $process.Id
            [void]$process.WaitForExit(5000)
        }
        $read = { param($file) try { (Get-Content $file -Raw -ErrorAction Stop) } catch { '' } }
        [pscustomobject]@{
            TimedOut = (-not $finished)
            ExitCode = if ($finished) { $process.ExitCode } else { $null }
            Output   = ("$(& $read $stdout)").Trim()
            Error    = ("$(& $read $stderr)").Trim()
        }
    } finally {
        Remove-Item $stdout, $stderr -Force -ErrorAction SilentlyContinue
    }
}

function Get-FileSha256([string]$Path) {
    (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
}

# Describes a program for diagnostics: path, size, hash.
function Describe-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return "$Path (missing)" }
    $item = Get-Item -LiteralPath $Path
    "$($item.FullName) $($item.Length) bytes sha256=$(Get-FileSha256 $Path)"
}

# Checks that a command-line tool is the Kairos CLI and not another program: it must print
# `kairos <version> (commit, date)` and exit with code 0 within the timeout. Returns an error
# message, or $null when everything is fine.
function Test-KairosCli([string]$Path, [string]$Version, [int]$TimeoutSeconds = 30) {
    $result = Invoke-Tool $Path @('--version') $TimeoutSeconds
    if ($result.TimedOut) {
        return "'$Path --version' did not exit within $TimeoutSeconds s (killed); it is probably the GUI app and not the command-line tool"
    }
    if ($result.ExitCode -ne 0) {
        return "'$Path --version' exited with code $($result.ExitCode): $($result.Output) $($result.Error)"
    }
    if ($result.Output -notmatch "^kairos $([regex]::Escape($Version)) \(") {
        return "'$Path --version' printed '$($result.Output)', expected 'kairos $Version (commit, date)'"
    }
    return $null
}
