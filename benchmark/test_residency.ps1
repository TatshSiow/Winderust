# Exercise the real sampler with synthetic process records. No application is started or stopped.
$ErrorActionPreference = 'Stop'
$observer = Join-Path $PSScriptRoot 'residency.ps1'
$output = New-Item -ItemType Directory -Path (Join-Path $PSScriptRoot "../target/residency-$([guid]::NewGuid())")

function Test-ResidencyRun([string]$Case, [string]$State, [switch]$Preview) {
    $clock = [DateTime]::UtcNow.AddMinutes(-1)
    $fixture = @{ seen = 0; child = $null; birth = $clock.AddSeconds(1) }
    function Get-Process($Id) {
        $task = [pscustomobject]@{
            Id = $Id; ProcessName = 'winderust'; Path = $observer; HasExited = $false
            Handle = [IntPtr]::Zero; MainWindowHandle = [IntPtr]::Zero
            StartTime = if ($Id -eq 101) { $clock } else { $fixture.birth }
            TotalProcessorTime = [TimeSpan]::Zero; Threads = @()
        }
        Add-Member -InputObject $task -MemberType ScriptMethod -Name Refresh -Value {}
        Add-Member -InputObject $task -MemberType ScriptMethod -Name Dispose -Value {}
        if ($Id -ne 101) { $fixture.child = $task }
        return $task
    }
    function Get-CimInstance($ClassName, $Filter, $Property, $OperationTimeoutSec) {
        if ($Filter -eq 'ProcessId=101') {
            $line = '"' + $observer + '"'
            if ($Preview -and $Case -ne 'wrong-mode') { $line += ' --cpui-preview' }
            return @{ ProcessId = 101; CreationDate = $clock; ExecutablePath = $observer; CommandLine = $line }
        }
        if ($Filter -ne "ParentProcessId=101 AND Name='winderust.exe'") { throw 'Unexpected lookup' }
        $fixture.seen++
        if ($Case -in 'missing','preview' -or ($Case -in 'late','unexpected' -and $fixture.seen -eq 1)) {
            return
        }
        if ($fixture.seen -eq 2) {
            switch ($Case) {
                { $_ -in 'replacement','pid-reuse' } {
                    $fixture.child.HasExited = $true
                    $fixture.birth = $clock.AddSeconds(2)
                }
                'exit' { $fixture.child.HasExited = $true; return }
                'query-failed' { throw 'No CIM evidence' }
                'gap' { return }
            }
        }
        $child = @{
            ParentProcessId = 101; ProcessId = 202; CreationDate = $fixture.birth
            ExecutablePath = $observer; CommandLine = '"' + $observer + '" --winderust-recovery-watchdog'
        }
        switch ($Case) {
            'replacement' { if ($fixture.seen -eq 2) { $child.ProcessId = 203 } }
            'wrong-argument' { $child.CommandLine += ' unrelated' }
            'wrong-generation' { $child.CreationDate = $clock }
            'unknown-generation' { $child.CreationDate = $null }
            'wrong-path' { $child.ExecutablePath += '.other' }
            'wrong-parent' { $child.ParentProcessId = 102 }
            'duplicates' { return $child, $child }
        }
        return $child
    }
    $file = Join-Path $output.FullName "$Case.jsonl"
    $delay = if ($Case -eq 'late') { 2 } else { 0 }
    $failed = $false
    try {
        & $observer -ProcessId 101 -Revision ('1' * 40) -Workload $Case -OutputFile $file -Seconds 1 -Interval 1 -Preview:$Preview -WatchdogWaitSeconds $delay
    } catch { $failed = $true }
    $rows = @(Get-Content -LiteralPath $file | ForEach-Object { ConvertFrom-Json $_ })
    $last = $rows[-1]
    $valid = $State -in 'verified','absent'
    $terminal = if ($valid) { 'end' } else { 'incomplete' }
    if ($failed -eq $valid -or $last.event -ne $terminal -or $last.helper_state -ne $State) {
        throw "$Case expected $State and $terminal. See $file"
    }
    if ($valid -and ($rows.Count -ne 4 -or $last.missed)) { throw "Missing samples in $file" }
    if ($Case -eq 'late' -and $rows[0].helper_initial -ne 'missing') { throw 'Delayed startup hidden' }
    if ($Case -eq 'preview' -and ($null -ne $last.helper_pid -or $rows[1].helper)) { throw 'Unexpected helper' }
    if ($State -eq 'replaced') {
        $expectedPid = if ($Case -eq 'pid-reuse') { 202 } else { 203 }
        if ($last.helper_epoch -ne 2 -or $rows[0].helper_created_utc -eq $last.helper_created_utc -or
            $last.helper_pid -ne $expectedPid -or $rows.Count -ne 3) {
            throw 'Replacement crossed helper epochs'
        }
    }
    Write-Host "$Case $State $terminal"
}

Test-ResidencyRun stable verified
Test-ResidencyRun late verified
Test-ResidencyRun replacement replaced
Test-ResidencyRun pid-reuse replaced
Test-ResidencyRun exit exited
Test-ResidencyRun missing missing
Test-ResidencyRun gap unobserved
Test-ResidencyRun query-failed unobserved
Test-ResidencyRun duplicates ambiguous
foreach ($case in 'wrong-argument','wrong-generation','unknown-generation','wrong-path','wrong-parent') {
    Test-ResidencyRun $case invalid
}
Test-ResidencyRun preview absent -Preview
Test-ResidencyRun unexpected unexpected -Preview
Test-ResidencyRun wrong-mode unobserved -Preview
