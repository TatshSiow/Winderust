# Only completed push runs of this repository's CI workflow can retire debt.
# A pull_request checkout is the merge candidate, with its target as first parent.
function Find-ArchitectureBaseline {
    param([string[]]$History, [string]$Branch, [scriptblock]$Lookup)

    $reviewed = (Get-Content -Raw -LiteralPath "$PSScriptRoot/reviewed-base.txt").Trim()
    # The release merge on main has the identical reviewed tree on its second parent.
    $release = '070f534031b329ceec1c1e00f72d4f590b7866c3'
    if (-not $Branch -or ($reviewed -notin $History -and $release -notin $History)) {
        throw 'No reviewed architecture baseline on the target history. Check the branch and fetch full history.'
    }
    foreach ($sha in $History) {
        if ($sha -eq $reviewed -or $sha -eq $release) {
            Write-Host "Using the reviewed Milestone 0 baseline $reviewed."
            return $reviewed
        }
        $response = & $Lookup $sha $Branch
        if ($null -eq $response.total_count -or $null -eq $response.workflow_runs -or
            $response.total_count -ne $response.workflow_runs.Count) {
            throw "Missing or incomplete CI history for $sha."
        }
        $runs = @($response.workflow_runs | Where-Object {
            $_.head_sha -ceq $sha -and $_.head_branch -ceq $Branch -and $_.event -ceq 'push'
        } | Sort-Object id -Descending)
        if ($runs.Count -and $runs[0].status -ceq 'completed' -and $runs[0].conclusion -ceq 'success') {
            Write-Host "Using successful $Branch CI run $($runs[0].id) at $sha."
            return $sha
        }
        Write-Host "Skipping $sha without a successful $Branch push run."
    }
}

function Get-ArchitectureBaseline {
    $history = @(git rev-list --first-parent --skip=1 HEAD)
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the target history.' }
    $branch = $env:GITHUB_BASE_REF
    if (!$branch) { $branch = if ($env:GITHUB_REF_TYPE -eq 'tag') { 'main' } else { $env:GITHUB_REF_NAME } }
    Find-ArchitectureBaseline $history $branch {
        param($sha, $target)
        $workflow = "$env:GITHUB_API_URL/repos/$env:GITHUB_REPOSITORY/actions/workflows/ci.yml"
        $query = "event=push&head_sha=$sha&branch=$([uri]::EscapeDataString($target))&per_page=100"
        Invoke-RestMethod -Uri "$workflow/runs?$query" -Headers @{
            Authorization = "Bearer $env:GH_TOKEN"
            Accept = 'application/vnd.github+json'
        } -ErrorAction Stop
    }
}
