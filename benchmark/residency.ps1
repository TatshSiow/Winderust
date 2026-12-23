# Observe an existing release process. Never launch, close or change application state.
param(
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Revision,
    [Parameter(Mandatory)][string]$Workload,
    [Parameter(Mandatory)][string]$OutputFile,
    [ValidateRange(1, 86400)][int]$Seconds = 28800,
    [ValidateRange(1, 300)][int]$Interval = 30,
    [switch]$ThreadSwitches,
    [switch]$Preview,
    [ValidateRange(0, 30)][int]$WatchdogWaitSeconds = 5
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
if (-not ('Residency' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Residency {
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool QueryProcessCycleTime(IntPtr process, out ulong cycles);
    [DllImport("user32.dll", SetLastError=true)]
    static extern uint GetGuiResources(IntPtr process, uint kind);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    delegate bool Visitor(IntPtr window, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumWindows(Visitor visit, IntPtr unused);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int size);
    // Process.MainWindowHandle can select a visible auxiliary window while parked.
    public static IntPtr Workspace(int pid, bool preview) {
        IntPtr result = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr unused) {
            int owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner != pid) return true;
            var title = new System.Text.StringBuilder(128);
            GetWindowText(window, title, title.Capacity);
            if (preview ? !title.ToString().StartsWith("Winderust \u00b7 ", StringComparison.Ordinal)
                        : title.ToString() != "Winderust") return true;
            result = window;
            return false;
        }, IntPtr.Zero);
        return result;
    }
    public static ulong? Cycles(IntPtr process) {
        ulong cycles;
        if (!QueryProcessCycleTime(process, out cycles)) return null;
        return cycles;
    }
    public static uint? Objects(IntPtr process, uint kind) {
        uint count = GetGuiResources(process, kind);
        if (count == 0 && Marshal.GetLastWin32Error() != 0) return null;
        return count;
    }
}
'@
}

function Read-ResidencyCounters($Task) {
    $Task.Refresh()
    if ($Task.HasExited) { throw 'Target exited before the end of the window' }
    $window = if ($Task.Id -eq $ProcessId) { [Residency]::Workspace($Task.Id, $Preview.IsPresent) } else { [IntPtr]::Zero }
    $threadTimes = @{}
    foreach ($thread in $Task.Threads) {
        try { $threadTimes[$thread.Id.ToString()] = $thread.TotalProcessorTime.Ticks }
        catch { $threadTimes[$thread.Id.ToString()] = $null }
    }
    return [ordered]@{
        cpu_100ns = $Task.TotalProcessorTime.Ticks
        cycles = [Residency]::Cycles($Task.Handle)
        private = $Task.PrivateMemorySize64
        ws = $Task.WorkingSet64
        peak_ws = $Task.PeakWorkingSet64
        handles = $Task.HandleCount
        gdi = [Residency]::Objects($Task.Handle, 0)
        user = [Residency]::Objects($Task.Handle, 1)
        threads = $Task.Threads.Count
        thread_cpu_100ns = $threadTimes
        workspace_found = $window -ne [IntPtr]::Zero
        visible = $window -ne [IntPtr]::Zero -and [Residency]::IsWindowVisible($window)
        iconic = [Residency]::IsIconic($window)
        foreground = $window -ne [IntPtr]::Zero -and $window -eq [Residency]::GetForegroundWindow()
    }
}

function Write-ResidencyRow($Row) {
    if (!$Row.Contains('utc')) { $Row.utc = [DateTime]::UtcNow.ToString('o') }
    $Row.helper_state = $watch.state
    $Row.helper_epoch = $watch.epoch
    $Row.helper_pid = if ($watch.task) { $watch.task.Id } else { $null }
    $Row.helper_created_utc = $watch.created
    $writer.WriteLine((ConvertTo-Json -InputObject $Row -Depth 6 -Compress))
    $writer.Flush()
}

function Test-ResidencyIdentity($Task, $Record) {
    # CIM reports microseconds. The pinned process handle supplies the full Windows timestamp.
    return $Record.ProcessId -eq $Task.Id -and $Record.ExecutablePath -ceq $Task.Path -and
        $Record.CreationDate -is [DateTime] -and
        [Math]::Abs(($Task.StartTime.ToUniversalTime() - $Record.CreationDate.ToUniversalTime()).Ticks) -lt 10
}

function Read-ResidencyWatchdog {
    $watch.state = 'unobserved'
    $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$ProcessId AND Name='winderust.exe'" -Property ProcessId,ParentProcessId,CreationDate,ExecutablePath,CommandLine -OperationTimeoutSec 5)
    if (!$children.Count) {
        if ($watch.task) {
            if ($watch.task.HasExited) { return 'exited' }
            return 'unobserved'
        }
        if ($Preview) { return 'absent' }
        return 'missing'
    }
    if ($children.Count -ne 1) { return 'ambiguous' }
    if ($Preview) { return 'unexpected' }
    $record = $children[0]
    if ($record.ParentProcessId -ne $ProcessId -or $record.ProcessId -le 0 -or
        $record.ExecutablePath -cne $exe -or
        $record.CommandLine -cnotmatch '^(?:"[^"]+"|[^"\s]+)\s+(?:--winderust-recovery-watchdog|"--winderust-recovery-watchdog")\s*$') {
        return 'invalid'
    }
    if ($watch.task -and !$watch.task.HasExited) {
        if (!(Test-ResidencyIdentity $watch.task $record)) { return 'invalid' }
        return 'verified'
    }
    $candidate = Get-Process -Id $record.ProcessId
    try {
        [void]$candidate.Handle
        if ($candidate.HasExited) { return 'exited' }
        $created = $candidate.StartTime.ToUniversalTime()
        if (!(Test-ResidencyIdentity $candidate $record) -or $created -lt $app.StartTime.ToUniversalTime()) {
            return 'invalid'
        }
        if ($watch.task) { $watch.task.Dispose() }
        $watch.task = $candidate
        $watch.created = $created.ToString('o')
        $candidate = $null
        $watch.epoch++
        if ($watch.epoch -gt 1) { return 'replaced' }
        return 'verified'
    } finally {
        if ($candidate) { $candidate.Dispose() }
    }
}

$app = Get-Process -Id $ProcessId
[void]$app.Handle
if ($app.ProcessName -ne 'winderust') { throw 'Expected a Winderust release process' }
$exe = $app.Path
$sha = (Get-FileHash -LiteralPath $exe).Hash
$watch = @{ task = $null; created = $null; epoch = 0; state = 'unobserved' }
$expected = if ($Preview) { 'absent' } else { 'verified' }
$stream = [IO.File]::Open($OutputFile, 'CreateNew', 'Write', 'Read')
$writer = [IO.StreamWriter]::new($stream)
try {
    $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$ProcessId" -Property ProcessId,CreationDate,ExecutablePath,CommandLine -OperationTimeoutSec 5
    $arguments = $parent.CommandLine -replace '^(?:"[^"]+"|[^"\s]+)', ''
    if (!$parent.CommandLine -or !(Test-ResidencyIdentity $app $parent) -or
        ($arguments -cmatch '\s(?:"--cpui-preview"|--cpui-preview)(?:\s|$)') -ne $Preview.IsPresent) {
        throw 'Target identity or preview mode does not match the requested workload'
    }
    $startup = [Diagnostics.Stopwatch]::StartNew()
    $watch.state = Read-ResidencyWatchdog
    $initial = $watch.state
    while ($watch.state -eq 'missing' -and $startup.Elapsed.TotalSeconds -lt $WatchdogWaitSeconds) {
        Start-Sleep -Milliseconds 500
        $watch.state = Read-ResidencyWatchdog
    }
    Write-ResidencyRow ([ordered]@{
        event = 'start'; revision = $Revision; sha256 = $sha; workload = $Workload
        pid = $app.Id; created_utc = $app.StartTime.ToUniversalTime().ToString('o')
        helper_expected = $expected; helper_initial = $initial; helper_wait_ms = $startup.Elapsed.TotalMilliseconds
        seconds = $Seconds; interval = $Interval
        thread_switches = $ThreadSwitches.IsPresent
        os = [Environment]::OSVersion.Version.ToString()
    })
    $timer = [Diagnostics.Stopwatch]::StartNew()
    if ($watch.state -ne $expected) { throw "Watchdog $($watch.state) before sampling" }
    $due = 0
    $missed = 0
    while ($true) {
        $wait = [int][Math]::Ceiling(1000 * $due - $timer.Elapsed.TotalMilliseconds)
        if ($wait -gt 0) { Start-Sleep -Milliseconds $wait }
        $elapsed = $timer.Elapsed.TotalSeconds
        $row = [ordered]@{
            event = 'sample'; due = $due; elapsed = $elapsed
            utc = [DateTime]::UtcNow.ToString('o')
            power = [string][System.Windows.Forms.SystemInformation]::PowerStatus.PowerLineStatus
            app = Read-ResidencyCounters $app
            switches = $null
        }
        if ($due -gt 0) {
            $watch.state = Read-ResidencyWatchdog
            if ($watch.state -ne $expected) { throw "Watchdog $($watch.state) during sampling" }
        }
        if ($watch.task) {
            $row.helper_elapsed = $timer.Elapsed.TotalSeconds
            $row.helper = Read-ResidencyCounters $watch.task
        }
        # Endpoint counts omit threads that retired between samples. A switch is not a wake.
        if ($ThreadSwitches) {
            try {
                $filter = "IDProcess=$ProcessId"
                if ($watch.task) { $filter += " OR IDProcess=$($watch.task.Id)" }
                $threads = Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter $filter -Property IDProcess,IDThread,ContextSwitchesPersec -OperationTimeoutSec 5
                $switches = @{}
                foreach ($thread in $threads) {
                    $switches["$($thread.IDProcess)/$($thread.IDThread)"] = $thread.ContextSwitchesPersec
                }
                if ($switches.Count) { $row.switches = $switches }
            } catch {
                $row.switch_error = $_.Exception.GetType().Name
            }
        }
        if ($app.HasExited) { throw 'Target exited during sampling' }
        if ($watch.task -and $watch.task.HasExited) {
            $watch.state = 'exited'
            throw 'Watchdog exited during sampling'
        }
        $row.collection_ms = ($timer.Elapsed.TotalSeconds - $elapsed) * 1000
        Write-ResidencyRow $row
        if ($due -eq $Seconds) { break }
        $next = [Math]::Min($Seconds, [int]([Math]::Floor($timer.Elapsed.TotalSeconds / $Interval) + 1) * $Interval)
        $missed += [Math]::Max(0, [int][Math]::Ceiling(($next - $due) / $Interval) - 1)
        $due = $next
    }
    Write-ResidencyRow @{event = 'end'; elapsed = $elapsed; missed = $missed}
} catch {
    if ($watch.task -and $watch.task.HasExited) { $watch.state = 'exited' }
    Write-ResidencyRow @{event = 'incomplete'; reason = $_.Exception.Message}
    throw
} finally {
    $writer.Dispose()
    $app.Dispose()
    if ($watch.task) { $watch.task.Dispose() }
}
