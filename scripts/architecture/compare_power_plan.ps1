# Run only on trusted commits. Both archives build a test binary with no native power effects.
param([string]$Candidate = 'HEAD')
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/../..").Path
$base = '1c7a7b89b78d77314d99bbc5e11c1b6ac1b2adec'
$head = git -C $root rev-parse --verify --end-of-options "$Candidate^{commit}"
if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40}$') { throw 'Expected a candidate commit.' }
$run = Join-Path $root "target/power-comparison/$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $run | Out-Null
Write-Host "Comparison directory $run"
Copy-Item -LiteralPath "$PSScriptRoot/fixtures/power_decisions.rs" -Destination $run
Get-FileHash -LiteralPath "$run/power_decisions.rs" | Format-List

function Invoke-PowerSnapshot([string]$Revision, [bool]$Previous) {
    $path = Join-Path $run $Revision
    New-Item -ItemType Directory -Path $path | Out-Null
    git -C $root archive --output="$path/source.tar" $Revision
    if ($LASTEXITCODE) { throw "Cannot archive $Revision." }
    tar -xf "$path/source.tar" -C $path
    if ($LASTEXITCODE) { throw "Cannot extract $Revision." }
    $tests = "$path/src/control/power_plan/tests"
    Copy-Item -LiteralPath "$run/power_decisions.rs" -Destination $tests
    Add-Content -LiteralPath "$tests.rs" -Value "`nmod power_decisions;" -Encoding ascii
    if ($Previous) {
        # Exercise the old Runtime clock guard verbatim. Fail closed if the pinned source changes.
        $runner = Get-Content -Raw "$path/src/runtime/automation/runner/power_plan_control.rs"
        $guard = [regex]::Match($runner, '(?s)if (wall_time\.is_none\(\).*?)\s*\{').Groups[1].Value
        $req = Get-Content -Raw "$path/src/runtime/automation/requirements.rs"
        $required = [regex]::Match($req, '(?ms)^pub\(super\) (fn by_time_rules_required\(.*?^\})').Groups[1].Value
        if (!$required -or !$guard.Contains('PausedWhilePluggedIn')) { throw 'Clock guard missing.' }
        $adapter = @"
use crate::activity::ActivityState;
$required
fn clock_wait(settings: &Settings, available: bool, decision: &DecisionOutcome) -> bool {
    let wall_time = available.then_some(());
    $guard
}
fn owner_hold(owner: TemporaryOwner, d: &DecisionOutcome) -> bool { owner.observation_unavailable(d) }
"@
    } else {
        $adapter = @'
use crate::runtime::observations::activity::ActivityState;
use crate::rules::decision_engine::waits_for_by_time as clock_wait;
fn owner_hold(owner: TemporaryOwner, d: &DecisionOutcome) -> bool { owner.held_for_observation(d) }
'@
    }
    Set-Content -LiteralPath "$tests/revision.rs" -Value $adapter -Encoding ascii
    # Separate Cargo targets prevent either snapshot reusing the other's test executable.
    $binary = "power_$($Revision.Substring(0,12))_$([guid]::NewGuid().ToString('N').Substring(0,8))"
    Add-Content -LiteralPath "$path/Cargo.toml" -Encoding ascii -Value @"

[[bin]]
name = "$binary"
path = "src/main.rs"
"@
    cargo test --locked --manifest-path "$path/Cargo.toml" --target-dir "$root/target" --bin $binary -- --exact control::power_plan::tests::power_decisions::compare_power_decisions
    if ($LASTEXITCODE) { throw "Probe failed for $Revision." }
    $trace = "$path/decisions.tsv"
    $count = [IO.File]::ReadLines($trace) | Measure-Object
    if ($count.Count -ne 518400) { throw "Unexpected row count $($count.Count)." }
    Get-FileHash -LiteralPath $trace | Format-List
}

Invoke-PowerSnapshot $base $true
Invoke-PowerSnapshot $head $false
$before = "$run/$base/decisions.tsv"
$after = "$run/$head/decisions.tsv"
if ((Get-FileHash $before).Hash -ne (Get-FileHash $after).Hash) {
    throw "Power decision mismatch. Compare $before and $after."
}
Write-Host "Matched all 518400 scenarios at $base and $head."
