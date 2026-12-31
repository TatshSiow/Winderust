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

function Assert-ListenerAbsent {
    $result = Invoke-ResidentQuery $image status
    if ($result.Code -ne 3 -or $result.Text) { throw 'Expected no resident endpoint.' }
}

Assert-ListenerAbsent
$workspace = Start-Process -FilePath $image -ArgumentList '--enable-read-only-cli' -WorkingDirectory $directory -WindowStyle Hidden -PassThru
try {
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    do {
        if ($workspace.HasExited) { throw 'Workspace exited before serving status.' }
        $result = Invoke-ResidentQuery $image status
        if ($result.Code -notin 3,6) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($result.Code -ne 0) { throw "Status failed ($($result.Code)): $($result.Error)" }
    $status = $result.Text | ConvertFrom-Json
    if ($status.outcome -ne 'ok' -or $status.protocol_version -ne 1 -or
        $null -eq $status.status.generation -or $status.status.worker_error_pending -ne $false) {
        throw 'Expected healthy live status.'
    }
    $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($workspace.Id)" |
        Where-Object { $_.ExecutablePath -eq $image -and $_.CommandLine -match ' "?--winderust-recovery-watchdog"?$' })
    if ($children.Count -ne 1) { throw 'Expected one recovery helper.' }
    $helper = Get-Process -Id $children[0].ProcessId
    $denied = Invoke-ResidentQuery $other status
    if ($denied.Code -ne 4 -or $denied.Text) { throw 'A different executable path must be denied.' }
    $unknown = Invoke-ResidentQuery $image "explain --pid $($workspace.Id)"
    if ($unknown.Code -ne 3) { throw 'Unexpected evidence for the workspace itself.' }
    $report = $unknown.Text | ConvertFrom-Json
    if ($report.outcome -ne 'unavailable' -or $report.process.pid -ne $workspace.Id -or
        $report.process.evidence.state -ne 'unavailable') { throw 'Missing or misdirected explanation.' }
    $again = Invoke-ResidentQuery $image status
    if ($again.Code -ne 0 -or ($again.Text | ConvertFrom-Json).outcome -ne 'ok' -or
        $workspace.HasExited -or $helper.HasExited) { throw 'Workspace ownership changed during queries.' }
} finally {
    if (!$workspace.HasExited) { $workspace.Kill() }
    if (!$workspace.WaitForExit(5000)) { throw 'Workspace termination unconfirmed.' }
    $workspace.Dispose()
}
if (!$helper.WaitForExit(15000)) { throw 'Recovery helper did not finish.' }
$helper.Dispose()
if (!(Select-String -LiteralPath (Join-Path $directory 'winderust-recovery.log') -SimpleMatch 'event=recovery.watchdog.finished' -Quiet)) {
    throw 'Helper did not confirm recovery completion.'
}
Assert-ListenerAbsent
Write-Host 'cli-workspace elevated=true status=ok other-image=denied explain=unavailable repeat=ok parent-loss=observed helper=exited endpoint=absent'
