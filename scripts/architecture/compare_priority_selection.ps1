# Run only trusted commits. Replace the five policy entry points in disposable archives.
param([string]$Candidate = 'HEAD', [switch]$BaselineOnly)
$ErrorActionPreference = 'Stop'
$root = git -C $PSScriptRoot rev-parse --show-toplevel
if ($LASTEXITCODE) { throw 'Run from a Winderust checkout.' }
$base = 'fa1c1272b05f527459fd4eb7891d54d351041492'
$run = Join-Path $root "target/m6c/selection/$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $run | Out-Null
Write-Host "Trace directory $run"
Copy-Item -LiteralPath "$PSScriptRoot/fixtures/priority_selection.rs" -Destination $run
$utf8 = [Text.UTF8Encoding]::new($false)

function Replace-Once([string]$File, [regex]$Pattern, [string]$Value) {
    $source = [IO.File]::ReadAllText($File)
    if ($Pattern.Matches($source).Count -ne 1) { throw "Unexpected source in $File." }
    [IO.File]::WriteAllText($File, $Pattern.Replace($source, $Value), $utf8)
}

function Invoke-SelectionReplay([string]$Revision) {
    $path = Join-Path $run $Revision
    New-Item -ItemType Directory -Path $path | Out-Null
    git -C $root archive --output="$path/source.tar" $Revision
    if ($LASTEXITCODE) { throw "Cannot archive $Revision." }
    tar -xf "$path/source.tar" -C $path
    if ($LASTEXITCODE) { throw "Cannot extract $Revision." }
    $runtime = "$path/src/runtime/automation"
    Replace-Once "$runtime.rs" '(?m)^mod tests;(?=\r?$)' 'pub(crate) mod tests;'
    Copy-Item -LiteralPath "$run/priority_selection.rs" -Destination "$runtime/tests"
    Add-Content -LiteralPath "$runtime/tests.rs" -Value 'pub(crate) mod priority_selection;' -Encoding ascii

    # Capture typed claims before any acquisition, ownership or native effect.
    $entry = '(?ms)^    pub\(crate\) fn apply_policy_claim\([^{]+?-> Result<(\w+ApplyOutcome), ProcessControlError> \{.*?^    \}'
    foreach ($name in 'memory_priority', 'thread_priority', 'io_priority', 'dynamic_priority_boost', 'gpu_priority') {
        $file = "$path/src/control/$name.rs"
        $body = [regex]::Match([IO.File]::ReadAllText($file), $entry)
        if (!$body.Success) { throw "Missing $name policy entry point." }
        $signature = $body.Value.Split('{')[0]
        $outcome = $body.Groups[1].Value
        $result = if ($name -eq 'thread_priority') {
            "$outcome { applied_threads: 1, ..Default::default() }"
        } else {
            "$($outcome)::Applied"
        }
        Replace-Once $file $entry @"
    #[allow(unused_variables)]
$signature{
        crate::runtime::automation::tests::priority_selection::dispatch(&claim, allow_cross_session_process_control)?;
        Ok($result)
    }
"@
    }

    $binary = "selection_$($Revision.Substring(0,12))_$([guid]::NewGuid().ToString('N').Substring(0,8))"
    Add-Content -LiteralPath "$path/Cargo.toml" -Encoding ascii -Value @"

[[bin]]
name = "$binary"
path = "src/main.rs"
"@
    $test = 'runtime::automation::tests::priority_selection::compare_priority_selection'
    cargo test --offline --locked --manifest-path "$path/Cargo.toml" --target-dir "$root/target" --bin $binary -- --exact $test --test-threads=1
    if ($LASTEXITCODE) { throw "Probe failed for $Revision." }
    $trace = "$path/priority-selection.tsv"
    $rows = ([IO.File]::ReadLines($trace) | Measure-Object).Count - 1
    if ($rows -lt 1) { throw "Empty trace for $Revision." }
    $digest = (Get-FileHash -LiteralPath $trace -Algorithm SHA256).Hash
    Write-Host "$Revision  $rows passes  $digest"
    if ($rows -ne 70 -or $digest -ne 'BD31F212DE7A996142584BE0A3FBD28514F6F728DA105C8E3F00E99829469EEC') { throw "Unexpected selection trace. Inspect $trace." }
}

Invoke-SelectionReplay $base
if (!$BaselineOnly) {
    $head = git -C $root rev-parse --verify --end-of-options "$Candidate^{commit}"
    if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40}$' -or $head -eq $base) {
        throw 'Expected a candidate commit distinct from the baseline.'
    }
    Invoke-SelectionReplay $head
}
