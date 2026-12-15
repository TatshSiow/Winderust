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

$branchLookup = {
    param($revision, $branch)
    if ($revision -eq 'missing') { return @{ total_count = 0; workflow_runs = @() } }
    $run = $success.Clone()
    $run.head_sha = $revision
    $run.head_branch = if ($revision -eq 'migration') { 'restruct' } else { 'dev' }
    if ($revision -eq 'failed') { $run.conclusion = 'failure' }
    @{ total_count = 1; workflow_runs = @($run) }
}
$integration = @('failed', 'missing', 'verified', $approved)
$migration = @('missing', 'migration', $approved)
$contains = { param($sha) $sha -ceq 'verified' }
# The dev checkpoint need not be in the migration's first-parent history.
$limits = Find-MigrationBaseline $integration $migration $branchLookup $null $contains
if ($limits -cne 'verified,missing,migration') {
    throw "Lost the dev checkpoint or a retirement limit: $limits"
}
$initial = Find-MigrationBaseline $integration @($approved) $branchLookup $null $contains
if ($initial -cne "verified,missing,$approved") {
    throw 'The first migration push must also enforce dev.'
}
Assert-HistoryRejected { Find-MigrationBaseline @() $migration $branchLookup $null $contains }
Assert-HistoryRejected { Find-MigrationBaseline @('failed', $approved) $migration $branchLookup $null { $true } }
Assert-HistoryRejected { Find-MigrationBaseline $migration $migration $branchLookup $null { $true } }
Assert-HistoryRejected { Find-MigrationBaseline $integration $migration $branchLookup $null { $false } }
Write-Host 'Architecture baseline selection tests passed.'
