$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/../baseline.ps1"

$approved = (Get-Content -Raw "$PSScriptRoot/../reviewed-base.txt").Trim()
$history = @('recent', 'older', $approved)
$success = @{
    head_sha = 'recent'
    head_branch = 'dev'
    event = 'push'
    status = 'completed'
    conclusion = 'success'
    id = 10
    run_attempt = 1
}
$lookup = {
    param($revision)
    if ($revision -in @('removed', 'intermediate')) { return @{ total_count = 0; workflow_runs = @() } }
    $run = $success.Clone()
    $run.head_sha = $revision
    if ($revision -eq 'recent') {
        foreach ($key in $change.Keys) { $run[$key] = $change[$key] }
    }
    @{ total_count = 1; workflow_runs = @($run) }
}

if ((Find-ArchitectureBaseline @($approved) dev { throw 'Unexpected lookup' }) -ne $approved) {
    throw 'Approved baseline was not used.'
}
foreach ($change in @(
    @{ conclusion = 'failure' }, @{ conclusion = 'cancelled' }, @{ status = 'in_progress' }
)) {
    if ((Find-ArchitectureBaseline $history dev $lookup) -ne 'older') {
        throw 'An unverified revision became the architecture baseline.'
    }
    $change.run_attempt = 2
    if ((Find-ArchitectureBaseline $history dev $lookup {
        param($runId, $number)
        if ($runId -ne 10 -or $number -ne 1) { throw 'Wrong attempt requested.' }
        $success
    }) -ne 'recent') {
        throw 'A rerun erased a previously successful checkpoint.'
    }
}

function Assert-HistoryRejected([scriptblock]$Check) {
    try { & $Check | Out-Null } catch { return }
    throw 'Incomplete or unavailable CI history was accepted.'
}
Assert-HistoryRejected { Find-ArchitectureBaseline @('unrelated') dev $lookup }
Assert-HistoryRejected { Find-ArchitectureBaseline $history dev { throw 'API unavailable' } }
Assert-HistoryRejected { Find-ArchitectureBaseline $history dev { @{ total_count = 1; workflow_runs = @() } } }
foreach ($change in @(
    @{ event = 'pull_request' }, @{ head_sha = 'other' }, @{ head_branch = 'other' },
    @{ run_attempt = $null }, @{ conclusion = $null }
)) {
    Assert-HistoryRejected { Find-ArchitectureBaseline $history dev $lookup }
}

$change = @{ run_attempt = 2; conclusion = 'failure' }
Assert-HistoryRejected { Find-ArchitectureBaseline $history dev $lookup { throw 'Attempt unavailable' } }
$other = $success.Clone()
$other.id = 11
Assert-HistoryRejected { Find-ArchitectureBaseline $history dev $lookup { $other } }
$failed = $success.Clone()
$failed.conclusion = 'cancelled'
if ((Find-ArchitectureBaseline $history dev $lookup { $failed }) -ne 'older') {
    throw 'A rerun with no successful attempt was accepted.'
}

# A failed batch may have skipped intermediate commits, or a successful run
# may have disappeared. Both trees must constrain the repair in either case.
$change = @{ conclusion = 'failure' }
$batch = @('recent', 'intermediate', 'removed', 'older', $approved)
if ((Find-ArchitectureBaseline $batch dev $lookup) -ne 'older,intermediate,removed') {
    throw 'Missing history silently discarded a retirement.'
}
if ((Find-ArchitectureBaseline @('removed', $approved) dev $lookup) -ne "$approved,removed") {
    throw 'Falling back to the release discarded a retirement.'
}
Write-Host 'Architecture baseline selection tests passed.'
