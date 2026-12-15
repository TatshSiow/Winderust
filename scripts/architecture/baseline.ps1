# Only completed push runs of this repository's CI workflow can retire debt.
# A pull_request checkout is the merge candidate, with its target as first parent.
function Find-ArchitectureBaseline {
    param([string[]]$History, [string]$Branch, [scriptblock]$Lookup, [scriptblock]$LookupAttempt)

    $reviewed = (Get-Content -Raw -LiteralPath "$PSScriptRoot/reviewed-base.txt").Trim()
    # The release merge on main has the identical reviewed tree on its second parent.
    $release = '070f534031b329ceec1c1e00f72d4f590b7866c3'
    if (-not $Branch -or ($reviewed -notin $History -and $release -notin $History)) {
        throw 'No reviewed architecture baseline on the target history. Check the branch and fetch full history.'
    }
    $limits = @()
    foreach ($sha in $History) {
        if ($sha -eq $reviewed -or $sha -eq $release) {
            Write-Host "Using the reviewed Milestone 0 baseline $reviewed."
            return (@($reviewed) + $limits) -join ','
        }
        $response = & $Lookup $sha $Branch
        if ($null -eq $response.total_count -or $null -eq $response.workflow_runs -or
            $response.total_count -ne $response.workflow_runs.Count) {
            throw "Missing or incomplete CI history for $sha."
        }
        # A deleted run and an intermediate commit in a batch both have no record.
        # Keep the tree as an extra limit. It cannot grant any new exceptions.
        if ($response.total_count -eq 0) {
            Write-Host "No CI record for $sha. Retaining its removals pending verification."
            $limits += $sha
            continue
        }
        foreach ($run in $response.workflow_runs) {
            if ($run.id -notmatch '^[1-9][0-9]*$' -or $run.run_attempt -notmatch '^[1-9][0-9]*$') {
                throw "Missing CI run identity or attempt number for $sha."
            }
            # GitHub replaces the visible conclusion on rerun. A prior success still counts.
            $attempt = $run
            for ($n = [int]$run.run_attempt; $n -ge 1; $n--) {
                if ($n -ne $run.run_attempt) { $attempt = & $LookupAttempt $run.id $n }
                if ($attempt.id -ne $run.id -or $attempt.run_attempt -ne $n -or
                    $attempt.head_sha -cne $sha -or $attempt.head_branch -cne $Branch -or
                    $attempt.event -cne 'push' -or !$attempt.status -or
                    ($attempt.status -ceq 'completed' -and !$attempt.conclusion)) {
                    throw "Unverified CI attempt $n of run $($run.id) for $sha."
                }
                if ($attempt.status -ceq 'completed' -and $attempt.conclusion -ceq 'success') {
                    Write-Host "Using successful $Branch CI run $($run.id) attempt $n at $sha."
                    return (@($sha) + $limits) -join ','
                }
            }
        }
        Write-Host "Skipping $sha without a successful $Branch push run."
    }
}

function Get-ArchitectureBaseline {
    $history = @(git rev-list --first-parent --skip=1 HEAD)
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the target history.' }
    $branch = $env:GITHUB_BASE_REF
    if (!$branch) { $branch = if ($env:GITHUB_REF_TYPE -eq 'tag') { 'main' } else { $env:GITHUB_REF_NAME } }
    $api = "$env:GITHUB_API_URL/repos/$env:GITHUB_REPOSITORY/actions"
    $headers = @{ Authorization = "Bearer $env:GH_TOKEN"; Accept = 'application/vnd.github+json' }
    Find-ArchitectureBaseline $history $branch {
        param($sha, $target)
        $query = "event=push&head_sha=$sha&branch=$([uri]::EscapeDataString($target))&per_page=100"
        Invoke-RestMethod -Uri "$api/workflows/ci.yml/runs?$query" -Headers $headers -ErrorAction Stop
    } {
        param($runId, $number)
        Invoke-RestMethod -Uri "$api/runs/$runId/attempts/$number" -Headers $headers -ErrorAction Stop
    }
}
