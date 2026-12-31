# This check deliberately ends its own fresh workspace to verify helper cleanup.
# Never run it on a developer desktop or in a persistent runner account.
$ErrorActionPreference = 'Stop'
$account = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    !$account.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
    (Get-Process -Name winderust -ErrorAction SilentlyContinue)) {
    throw 'CLI session verification requires a disposable, elevated, empty hosted Windows runner.'
}

cargo build --locked --bin winderust
if ($LASTEXITCODE) { throw 'Default CLI build failed.' }
$directory = New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP ([guid]::NewGuid()))
$image = Join-Path $directory 'winderust.exe'
$other = Join-Path $directory 'other.exe'
Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../target/debug/winderust.exe') -Destination $image
New-Item -ItemType HardLink -Path $other -Target $image | Out-Null

function Invoke-ResidentQuery([string]$Path, [string]$Arguments) {
    $info = [Diagnostics.ProcessStartInfo]::new($Path, "cli $Arguments --json")
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $reader = [Diagnostics.Process]::Start($info)
    try {
        $output = $reader.StandardOutput.ReadToEndAsync()
        $errors = $reader.StandardError.ReadToEndAsync()
        if (!$reader.WaitForExit(6000)) {
            $reader.Kill()
            throw "Query stalled: $Arguments"
        }
        if (!$output.Wait(2000) -or !$errors.Wait(2000)) { throw 'Incomplete redirected streams.' }
        [pscustomobject]@{ Code = $reader.ExitCode; Text = $output.Result; Error = $errors.Result }
    } finally {
        $reader.Dispose()
    }
}

function Assert-ListenerAbsent([string]$Query = 'status') {
    $result = Invoke-ResidentQuery $image $Query
    if ($result.Code -ne 3 -or $result.Text -or $result.Error -notmatch '^unavailable:') {
        throw "Expected no resident endpoint for $Query."
    }
}

function Assert-OfflineCapabilities {
    $result = Invoke-ResidentQuery $image capabilities
    if ($result.Code -ne 0 -or $result.Error) { throw 'Offline capability query failed.' }
    $caps = $result.Text | ConvertFrom-Json
    $product = & (Join-Path $PSScriptRoot 'release_package.ps1')
    if ($caps.version -cne $product.version -or $caps.protocol_version -ne 1 -or
        $caps.request_id -ne 1 -or $caps.commands_per_invocation -ne 1 -or
        ($caps.commands -join '|') -cne 'help|version|capabilities --json|status --json|explain --pid <pid> --json' -or
        $caps.resident_queries -ne $true -or $caps.resident_opt_in -cne '--enable-read-only-cli' -or
        ($caps.observed_claims -join '|') -cne 'app_suspension|adaptive_restraint' -or
        $caps.max_restraint_rows -ne 256 -or $caps.mutations -ne $false) {
        throw 'Unexpected read-only CLI capabilities.'
    }
    if (Get-Process -Name winderust -ErrorAction SilentlyContinue) { throw 'CLI started a workspace or helper.' }
}

function Get-WorkspaceHelper([Diagnostics.Process]$Workspace) {
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    do {
        if ($Workspace.HasExited) { throw 'Workspace exited before starting recovery.' }
        $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($Workspace.Id)" |
            Where-Object { $_.ExecutablePath -eq $image -and $_.CommandLine -match ' "?--winderust-recovery-watchdog"?$' })
        if ($children.Count) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($children.Count -ne 1) { throw 'Expected one recovery helper.' }
    Get-Process -Id $children[0].ProcessId
}

function Read-PublishedView($Result, [string]$Field, [string]$Outcome) {
    $reply = $Result.Text | ConvertFrom-Json
    $view = $reply.$Field
    if ($reply.protocol_version -ne 1 -or $reply.request_id -ne 1 -or $reply.outcome -cne $Outcome -or
        $view.generation -isnot [long] -or $view.generation -lt 1 -or
        $view.PSObject.Properties.Name -cnotcontains 'observed_age_ms' -or $null -ne $view.observed_age_ms) {
        throw "Expected a published $Field view with unknown observation age."
    }
    $view
}

function Assert-IdleStatus($Result) {
    if ($Result.Code -ne 0 -or $Result.Error) { throw "Status failed ($($Result.Code)): $($Result.Error)" }
    $status = Read-PublishedView $Result status ok
    if ($status.automation_enabled -ne $true -or $status.worker_accepting_work -ne $false -or
        $status.worker_error_pending -ne $false -or $status.system_requested -ne $false -or
        $status.display_requested -ne $false -or $null -ne $status.timer_resolution_requested_100ns -or
        $status.app_suspension.adjusted_processes -ne 0 -or $status.adaptive_engine_process.adjusted_processes -ne 0) {
        throw 'Expected idle automation without active claims.'
    }
}

function Assert-EnabledQueries([Diagnostics.Process]$Workspace, [Diagnostics.Process]$Helper) {
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    do {
        if ($Workspace.HasExited) { throw 'Workspace exited before serving status.' }
        $result = Invoke-ResidentQuery $image status
        if ($result.Code -notin 3,6) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    Assert-IdleStatus $result
    $denied = Invoke-ResidentQuery $other status
    if ($denied.Code -ne 4 -or $denied.Text) { throw 'A different executable path must be denied.' }
    foreach ($value in '0', '00000000007', '4294967296', [char]0xFF17) {
        $invalid = Invoke-ResidentQuery $image "explain --pid $value"
        if ($invalid.Code -ne 2 -or $invalid.Text -or $invalid.Error -cnotmatch '^invalid_input:') {
            throw "Invalid PID was not rejected locally: $value"
        }
    }
    foreach ($value in $Workspace.Id.ToString('D10'), '4294967295') {
        $unknown = Invoke-ResidentQuery $image "explain --pid $value"
        if ($unknown.Code -ne 3 -or $unknown.Error -cnotmatch '^unavailable:') { throw "Unexpected evidence for PID $value." }
        $process = Read-PublishedView $unknown process unavailable
        if ($process.pid -isnot [long] -or $process.pid -ne [long]$value -or
            $process.evidence.state -cne 'unavailable') { throw "Misdirected explanation for PID $value." }
    }
    Assert-IdleStatus (Invoke-ResidentQuery $image status)
    if ($Workspace.HasExited -or $Helper.HasExited) { throw 'Workspace ownership changed during queries.' }
}

function Assert-DefaultOff([Diagnostics.Process]$Workspace, [Diagnostics.Process]$Helper) {
    if (!$Workspace.WaitForInputIdle(25000)) { throw 'Default workspace did not enter its message loop.' }
    Assert-ListenerAbsent
    Assert-ListenerAbsent "explain --pid $($Workspace.Id)"
    $duplicate = Start-Process @launch -ArgumentList '--enable-read-only-cli'
    try {
        if (!$duplicate.WaitForExit(6000) -or $duplicate.ExitCode -ne 0) {
            throw 'Second launch did not yield to the existing workspace.'
        }
    } finally {
        if (!$duplicate.HasExited) {
            $duplicate.Kill()
            if (!$duplicate.WaitForExit(5000)) { throw 'Second launch termination unconfirmed.' }
        }
        $duplicate.Dispose()
    }
    Assert-ListenerAbsent
    Assert-ListenerAbsent "explain --pid $($Workspace.Id)"
    if ($Workspace.HasExited -or $Helper.HasExited) { throw 'Default workspace or helper exited during queries.' }
}

$launch = @{ FilePath = $image; WorkingDirectory = $directory; WindowStyle = 'Hidden'; PassThru = $true }
$log = Join-Path $directory 'winderust-recovery.log'
Assert-OfflineCapabilities
Assert-ListenerAbsent
foreach ($enabled in $true, $false) {
    # Reuse the same image and directory to catch persisted consent. Count only new log lines.
    $prior = if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log).Count } else { 0 }
    $workspace = if ($enabled) {
        Start-Process @launch -ArgumentList '--enable-read-only-cli'
    } else {
        Start-Process @launch
    }
    $helper = $null
    try {
        $helper = Get-WorkspaceHelper $workspace
        if ($enabled) { Assert-EnabledQueries $workspace $helper }
        else { Assert-DefaultOff $workspace $helper }
        $current = Get-WorkspaceHelper $workspace
        try {
            if ($helper.HasExited -or $current.Id -ne $helper.Id) { throw 'Recovery helper changed during queries.' }
        } finally {
            $current.Dispose()
        }
    } finally {
        if (!$workspace.HasExited) { $workspace.Kill() }
        if (!$workspace.WaitForExit(5000)) { throw 'Workspace termination unconfirmed.' }
        $workspace.Dispose()
        if ($helper) {
            if (!$helper.WaitForExit(15000)) { throw 'Recovery helper did not finish.' }
            $marker = "pid=$($helper.Id) event=recovery.watchdog.finished "
            $helper.Dispose()
            if (!(Get-Content -LiteralPath $log | Select-Object -Skip $prior | Select-String -SimpleMatch $marker -Quiet)) {
                throw 'Helper did not confirm recovery completion for this launch.'
            }
        }
    }
    Assert-ListenerAbsent
    Assert-ListenerAbsent 'explain --pid 4294967295'
}
Write-Host 'cli-contract capabilities=offline pid=bounded age=unknown idle=confirmed helper=unchanged'
Write-Host 'cli-workspace elevated=true status=ok other-image=denied explain=unavailable repeat=ok parent-loss=observed helper=exited endpoint=absent default=off second-launch=off'
