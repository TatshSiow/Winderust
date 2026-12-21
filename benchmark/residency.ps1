# Observe an existing release process. Never launch, close or change application state.
param(
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Revision,
    [Parameter(Mandatory)][string]$Workload,
    [Parameter(Mandatory)][string]$OutputFile,
    [ValidateRange(1, 86400)][int]$Seconds = 28800,
    [ValidateRange(1, 300)][int]$Interval = 30,
    [switch]$ThreadSwitches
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
    $window = $Task.MainWindowHandle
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
        visible = $window -ne [IntPtr]::Zero -and [Residency]::IsWindowVisible($window)
        iconic = [Residency]::IsIconic($window)
        foreground = $window -ne [IntPtr]::Zero -and $window -eq [Residency]::GetForegroundWindow()
    }
}

function Write-ResidencyRow($Row) {
    if (!$Row.Contains('utc')) { $Row.utc = [DateTime]::UtcNow.ToString('o') }
    $writer.WriteLine((ConvertTo-Json -InputObject $Row -Depth 6 -Compress))
    $writer.Flush()
}

$app = Get-Process -Id $ProcessId
if ($app.ProcessName -ne 'winderust') { throw 'Expected a Winderust release process' }
$exe = $app.Path
$sha = (Get-FileHash -LiteralPath $exe).Hash
$helper = $null
$children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$ProcessId AND Name='winderust.exe'")
if ($children.Count -gt 1) { throw 'Ambiguous helper' }
if ($children.Count -eq 1) {
    if ($children[0].ExecutablePath -ne $exe -or
        $children[0].CommandLine -notmatch ' --winderust-recovery-watchdog(\s|$)') {
        throw 'Unexpected child process'
    }
    $helper = Get-Process -Id $children[0].ProcessId
}
$stream = [IO.File]::Open($OutputFile, 'CreateNew', 'Write', 'Read')
$writer = [IO.StreamWriter]::new($stream)
try {
    Write-ResidencyRow ([ordered]@{
        event = 'start'; revision = $Revision; sha256 = $sha; workload = $Workload
        pid = $app.Id; created_utc = $app.StartTime.ToUniversalTime().ToString('o')
        helper_pid = $(if ($helper) { $helper.Id } else { $null }); seconds = $Seconds; interval = $Interval
        thread_switches = $ThreadSwitches.IsPresent
        os = [Environment]::OSVersion.Version.ToString()
    })
    $timer = [Diagnostics.Stopwatch]::StartNew()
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
        if ($helper) { $row.helper = Read-ResidencyCounters $helper }
        # Endpoint counts omit threads that retired between samples. A switch is not a wake.
        if ($ThreadSwitches) {
            try {
                $filter = "IDProcess=$ProcessId"
                if ($helper) { $filter += " OR IDProcess=$($helper.Id)" }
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
        $row.collection_ms = ($timer.Elapsed.TotalSeconds - $elapsed) * 1000
        Write-ResidencyRow $row
        if ($due -eq $Seconds) { break }
        $next = [Math]::Min($Seconds, [int]([Math]::Floor($timer.Elapsed.TotalSeconds / $Interval) + 1) * $Interval)
        $missed += [Math]::Max(0, [int][Math]::Ceiling(($next - $due) / $Interval) - 1)
        $due = $next
    }
    if ($app.HasExited -or ($helper -and $helper.HasExited)) { throw 'Unexpected exit' }
    Write-ResidencyRow @{event = 'end'; elapsed = $elapsed; missed = $missed}
} finally {
    $writer.Dispose()
    $app.Dispose()
    if ($helper) { $helper.Dispose() }
}
