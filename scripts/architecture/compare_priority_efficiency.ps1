# Trusted revisions only. The probe runs in disposable source archives against FakePlatform.
param([string]$Candidate = 'HEAD', [switch]$BaselineOnly, [switch]$CorrectedReference)
$ErrorActionPreference = 'Stop'
$root = git -C $PSScriptRoot rev-parse --show-toplevel
if ($LASTEXITCODE) { throw 'Run from a Winderust checkout.' }
$base = '3bd80bc565b600367d69a65cdc9c44ea20e65f10'
# 4 starting claim combinations, 22 transitions, 14 fault modes, 6 checkpoints.
$baselineHash = 'C6BC5A74287809F173D3BA1C7EBC7E8538754FF0578A215B841F2AC9C4E4D758'
# The original pair remains reproducible with -Candidate ae22de6f.
# Replay both withdrawal corrections before the manager move. The original
# single-target fix (cc063c20) has the same digest as the sibling fix below.
if ($CorrectedReference) {
    $base = '85b2b6c82877ba4ef731776ecf6f1ef17948760c'
    $baselineHash = 'BB0460CB96F8E63A2B1939281E99EEDDF9E9F88B15EC2AEA0FE196B5C05CA7FA'
}
if (!$BaselineOnly) {
    $head = git -C $root rev-parse --verify --end-of-options "$Candidate^{commit}"
    if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40}$' -or $head -eq $base) {
        throw 'Expected a candidate commit distinct from the baseline.'
    }
}
$run = Join-Path $root "target/m6c/comparison/runs/$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $run | Out-Null
Write-Host "Comparison directory $run"
Copy-Item -LiteralPath "$PSScriptRoot/fixtures/priority_efficiency.rs" -Destination $run
Get-FileHash -LiteralPath "$run/priority_efficiency.rs" | Format-List

function Invoke-PrioritySnapshot([string]$Revision, [bool]$Previous) {
    $path = Join-Path $run $Revision
    New-Item -ItemType Directory -Path $path | Out-Null
    git -C $root archive --output="$path/source.tar" $Revision
    if ($LASTEXITCODE) { throw "Cannot archive $Revision." }
    tar -xf "$path/source.tar" -C $path
    if ($LASTEXITCODE) { throw "Cannot extract $Revision." }
    $tests = "$path/src/control/priority_efficiency/tests"
    Copy-Item -LiteralPath "$run/priority_efficiency.rs" -Destination $tests
    Add-Content -LiteralPath "$tests.rs" -Value 'mod priority_efficiency;' -Encoding ascii
    if ($Previous) {
        # Only widen the old controller parameters, including borrowed status helpers.
        $utf8 = [Text.UTF8Encoding]::new($false)
        $pattern = [regex]'controller: &(?:mut )?PriorityEfficiencyController(?=,)'
        foreach ($name in 'process_priority', 'efficiency_mode') {
            $source = "$path/src/features/priority_control/$name.rs"
            $old = [IO.File]::ReadAllText($source)
            $expected = if ($name -eq 'process_priority') { 9 } else { 7 }
            if ($pattern.Matches($old).Count -ne $expected) { throw "Unexpected $name signature count." }
            $wide = $pattern.Replace($old, '$&<impl crate::control::priority_efficiency::PriorityEfficiencyPlatform>')
            [IO.File]::WriteAllText($source, $wide, $utf8)
        }
        $module = 'crate::features::priority_control'
    } else {
        $module = 'crate::runtime::automation::priority_compound'
    }
    Set-Content -LiteralPath "$tests/revision.rs" -Encoding ascii -Value @"
use $($module)::{efficiency_mode::EfficiencyModeManager, process_priority::{ProcessPriorityHandoff as ManagerHandoff, ProcessPriorityManager}};
"@
    # Distinct test binaries cannot be reused across revisions. Dependency artifacts are shared.
    $binary = "priority_$($Revision.Substring(0,12))_$([guid]::NewGuid().ToString('N').Substring(0,8))"
    Add-Content -LiteralPath "$path/Cargo.toml" -Encoding ascii -Value @"

[[bin]]
name = "$binary"
path = "src/main.rs"
"@
    cargo test --offline --locked --manifest-path "$path/Cargo.toml" --target-dir "$root/target" --bin $binary -- --exact control::priority_efficiency::tests::priority_efficiency::compare_priority_efficiency
    if ($LASTEXITCODE) { throw "Probe failed for $Revision." }
    $trace = "$path/priority-efficiency.tsv"
    $count = ([IO.File]::ReadLines($trace) | Measure-Object).Count
    if ($count -ne 7392) { throw "Unexpected trace count $count." }
    Write-Host "$count trace rows for $Revision"
    $digest = Get-FileHash -LiteralPath $trace -Algorithm SHA256
    $digest | Format-List
    if ($Previous -and $digest.Hash -ne $baselineHash) {
        throw "Baseline changed at $Revision. Inspect $trace before comparing a candidate."
    }
}

Invoke-PrioritySnapshot $base $true
if (!$BaselineOnly) {
    Invoke-PrioritySnapshot $head $false
    $before = "$run/$base/priority-efficiency.tsv"
    $after = "$run/$head/priority-efficiency.tsv"
    if ((Get-FileHash $before).Hash -ne (Get-FileHash $after).Hash) {
        throw "Priority or Efficiency Mode mismatch. Compare $before and $after."
    }
    Write-Host "Matched $base and $head."
}
