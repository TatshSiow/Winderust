$ErrorActionPreference = 'Stop'
$cases = @(
    'by_running_app_session_recovery_traces_adaptive_candidates'
    'trace_shared_visibility_after_owner_path_lookup_recovers'
    'overlay_changes_only_the_selected_slot_and_restores_the_previous_source'
)
New-Item -ItemType Directory -Force -Path target/architecture | Out-Null
$trace = 'target/architecture/observation-traces.txt'
& cargo test --locked --bin winderust -- @cases --nocapture --test-threads=1 | Tee-Object -FilePath $trace
if ($LASTEXITCODE) { throw 'Observation diagnostics failed.' }
# Require the recovery observations, without freezing the inherited outcomes as policy.
foreach ($marker in @('3 passed', 'S1 Adaptive at', 'S1 healthy parking refresh', 'V1 later consumer', 'V1 uncached capture')) {
    if (!(Select-String -LiteralPath $trace -SimpleMatch -Pattern $marker -Quiet)) {
        throw "Incomplete observation trace. Missing $marker."
    }
}
