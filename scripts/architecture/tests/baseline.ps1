$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/../baseline.ps1"

$approved = (Get-Content -Raw "$PSScriptRoot/../reviewed-base.txt").Trim()
$history = @('bad', 'green', $approved)
$lookup = {
    param($revision)
    $run = @{
        head_sha = $revision
        head_branch = 'dev'
        event = 'push'
        status = 'completed'
        conclusion = 'success'
        id = 10
    }
    if ($revision -eq 'bad') {
        foreach ($key in $change.Keys) { $run[$key] = $change[$key] }
    }
    @{ total_count = 1; workflow_runs = @($run) }
}
foreach ($change in @(
    @{ conclusion = 'failure' }, @{ conclusion = 'cancelled' },
    @{ status = 'in_progress' }, @{ event = 'pull_request' },
    @{ head_sha = 'other' }, @{ head_branch = 'other' }
)) {
    if ((Find-ArchitectureBaseline $history dev $lookup) -ne 'green') {
        throw 'An unverified revision became the architecture baseline.'
    }
}
if ((Find-ArchitectureBaseline @($approved) dev { throw 'Unexpected lookup' }) -ne $approved) {
    throw 'Approved baseline was not used.'
}
foreach ($invalid in @(
    { Find-ArchitectureBaseline @('unrelated') dev $lookup },
    { Find-ArchitectureBaseline $history dev { throw 'API unavailable' } },
    { Find-ArchitectureBaseline $history dev { @{ total_count = 1; workflow_runs = @() } } }
)) {
    $rejected = $false
    try { & $invalid | Out-Null } catch { $rejected = $true }
    if (!$rejected) { throw 'Incomplete or unavailable CI history was accepted.' }
}
Write-Host 'Architecture baseline selection tests passed.'
