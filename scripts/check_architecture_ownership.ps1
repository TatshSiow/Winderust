param([string]$BaseCommit = $env:WINDERUST_ARCHITECTURE_BASE)

$ErrorActionPreference = 'Stop'

$productSources = @('src', 'tests', 'build.rs')
if (Test-Path -LiteralPath 'crates' -PathType Container) {
    $productSources += 'crates'
}

function Assert-NoUnexpectedWriter {
    param(
        [string]$Mechanism,
        [string]$ApiPattern,
        [string]$AllowedLocationPattern
    )

    $matches = @(& rg -n -S --no-ignore --hidden --glob '*.rs' $ApiPattern @productSources)
    $searchExitCode = $LASTEXITCODE
    if ($searchExitCode -gt 1) {
        throw "Source search failed for $Mechanism with exit code $searchExitCode."
    }

    $unexpected = @($matches | Where-Object { $_ -notmatch $AllowedLocationPattern })
    if ($unexpected.Count -gt 0) {
        $unexpected | Write-Output
        throw "Unexpected raw writer or import for $Mechanism."
    }

    Write-Host "Architecture ownership gate passed: $Mechanism"
}

function Assert-NoSourceMatch {
    param(
        [string]$Boundary,
        [string]$Pattern,
        [string[]]$Paths
    )

    $matches = @(& rg -n -S --glob '*.rs' $Pattern @Paths)
    $searchExitCode = $LASTEXITCODE
    if ($searchExitCode -gt 1) {
        throw "Source search failed for $Boundary with exit code $searchExitCode."
    }
    if ($matches.Count -gt 0) {
        $matches | Write-Output
        throw "Architecture boundary violated: $Boundary."
    }

    Write-Host "Architecture ownership gate passed: $Boundary"
}

function Assert-SourceMatchCount {
    param(
        [string]$Boundary,
        [string]$Pattern,
        [string[]]$Paths,
        [int]$ExpectedCount
    )

    $matches = @(& rg -n -S --glob '*.rs' $Pattern @Paths)
    $searchExitCode = $LASTEXITCODE
    if ($searchExitCode -gt 1) {
        throw "Source search failed for $Boundary with exit code $searchExitCode."
    }
    if ($matches.Count -ne $ExpectedCount) {
        $matches | Write-Output
        throw "Architecture boundary violated: $Boundary expected $ExpectedCount match(es), found $($matches.Count)."
    }

    Write-Host "Architecture ownership gate passed: $Boundary"
}

$frontEnd = @('src/ui.rs', 'src/ui')
$workspacePaths = @('src/ui/workspace.rs', 'src/ui/workspace')
$processList = @(
    'src/ui/process_list.rs', 'src/ui/process_list',
    'src/application/process_list_values.rs', 'src/application/process_list_values'
)
$cpuAllocation = @(
    'src/features/cpu_control/cpu_allocation.rs', 'src/features/cpu_control/cpu_allocation',
    'src/runtime/automation/static_placement.rs', 'src/runtime/automation/placement_generation.rs',
    'src/runtime/automation/placement_generation'
)
$cpuLimiter = @(
    'src/features/cpu_control/cpu_limiter.rs', 'src/features/cpu_control/cpu_limiter',
    'src/runtime/automation/cpu_limiter.rs', 'src/runtime/automation/cpu_limiter'
)
$adaptiveEngine = @(
    'src/features/cpu_control/adaptive_engine_process.rs', 'src/features/cpu_control/adaptive_engine_process',
    'src/runtime/automation/adaptive_engine.rs', 'src/runtime/automation/adaptive_engine'
)

Assert-NoUnexpectedWriter `
    -Mechanism 'Interrupt Timing trace ownership' `
    -ApiPattern '\b(?:StartTraceW|ControlTraceW)\b' `
    -AllowedLocationPattern '^src\\platform\\windows\\interrupt_timing\\worker\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'process priority class' `
    -ApiPattern 'SetPriorityClass' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\(?:priority_efficiency|self_power))\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'process power throttling and memory priority' `
    -ApiPattern 'SetProcessInformation' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\(?:memory_priority|priority_efficiency|self_power))\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single Process Priority production adapter call' `
    -Pattern 'SetPriorityClass\s*\(' `
    -Paths @('src/platform/windows/priority_efficiency.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single process Power Throttling production adapter call' `
    -Pattern 'SetProcessInformation\s*\(' `
    -Paths @('src/platform/windows/priority_efficiency.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Winderust self-power priority adapter call' `
    -Pattern 'SetPriorityClass\s*\(' `
    -Paths @('src/platform/windows/self_power.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Winderust self-power throttling adapter call' `
    -Pattern 'SetProcessInformation\s*\(' `
    -Paths @('src/platform/windows/self_power.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Winderust self-power controller owns lifecycle without raw Win32' `
    -Pattern 'GetCurrentProcess|GetPriorityClass|SetPriorityClass|GetProcessInformation|SetProcessInformation|PROCESS_POWER_THROTTLING_STATE|windows_sys|unsafe' `
    -Paths @('src/backend/self_power.rs')

Assert-NoSourceMatch `
    -Boundary 'Winderust self-power Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/self_power.rs')

Assert-NoSourceMatch `
    -Boundary 'Priority and Efficiency controller owns compound transactions without raw Win32' `
    -Pattern 'GetPriorityClass|SetPriorityClass|GetProcessInformation|SetProcessInformation|PROCESS_POWER_THROTTLING_STATE|windows_sys|unsafe' `
    -Paths @('src/control/priority_efficiency.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Process Priority feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_priority\(|struct AdjustedProcess|struct ProcessHandle|GetPriorityClass|SetPriorityClass|record_process_change' `
    -Paths @('src/features/priority_control/process_priority.rs', 'src/runtime/automation/priority_compound/process_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Efficiency Mode mutation or restore owner' `
    -Pattern 'apply_efficiency_mode_once|current_efficiency_mode|struct ThrottledProcess|struct ProcessHandle|impl Drop|GetPriorityClass|SetPriorityClass|GetProcessInformation|SetProcessInformation|record_process_change|ProcessValue' `
    -Paths @('src/features/priority_control/efficiency_mode.rs', 'src/runtime/automation/priority_compound/efficiency_mode.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Adaptive Engine priority or Power Throttling owner' `
    -Pattern 'struct AdjustedProcess|struct BoostedProcess|previous_priority|applied_priority|restore_adjusted|restore_boosted|GetPriorityClass|SetPriorityClass|GetProcessInformation|SetProcessInformation|record_process_change|ProcessValue::PriorityClass|ProcessValue::power_throttling' `
    -Paths $adaptiveEngine

Assert-NoSourceMatch `
    -Boundary 'Process List does not own Process Priority or Efficiency Mode restoration' `
    -Pattern 'process_priority::apply_once|efficiency_mode::apply_efficiency_mode_once|process_quick_action_restore|process_efficiency_mode_overrides' `
    -Paths ($workspacePaths + $processList)

Assert-SourceMatchCount `
    -Boundary 'single Memory Priority production adapter call' `
    -Pattern 'SetProcessInformation\s*\(' `
    -Paths @('src/platform/windows/memory_priority.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Memory Priority controller owns transactions without raw Win32' `
    -Pattern 'GetProcessInformation|SetProcessInformation|MEMORY_PRIORITY_INFORMATION|windows_sys|unsafe' `
    -Paths @('src/control/memory_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Memory Priority feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_priority\(|struct AdjustedProcess|struct ProcessHandle|MEMORY_PRIORITY_INFORMATION|GetProcessInformation|SetProcessInformation|record_process_change' `
    -Paths @('src/features/priority_control/memory_priority.rs', 'src/runtime/automation/memory_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'Process List does not own Memory Priority mutation or restoration' `
    -Pattern 'memory_priority::apply_once|memory_priority::current_priority|quick_apply_memory_priority|current_memory_priority\(' `
    -Paths $processList

Assert-NoSourceMatch `
    -Boundary 'Adaptive Engine does not own a Memory Priority writer' `
    -Pattern 'MEMORY_PRIORITY_INFORMATION|ProcessMemoryPriorityClass|ProcessValue::MemoryPriority' `
    -Paths $adaptiveEngine

Assert-SourceMatchCount `
    -Boundary 'single Memory Trim production adapter call' `
    -Pattern 'SetProcessWorkingSetSize\s*\(' `
    -Paths @('src/platform/windows/memory_trim.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Memory Trim controller owns command semantics without raw Win32' `
    -Pattern 'SetProcessWorkingSetSize|K32GetProcessMemoryInfo|GetProcessTimes|windows_sys|unsafe' `
    -Paths @('src/control/memory_trim.rs')

Assert-NoSourceMatch `
    -Boundary 'Memory Trim feature remains policy-only' `
    -Pattern 'SetProcessWorkingSetSize|K32GetProcessMemoryInfo|GetProcessTimes|PROCESS_SET_QUOTA|struct ProcessHandle|GlobalMemoryStatusEx|windows_sys|MemoryTrimController|MemoryTrimPlatform|unsafe' `
    -Paths @('src/features/watchdog/memory_trim.rs', 'src/features/watchdog/memory_trim')

Assert-NoSourceMatch `
    -Boundary 'Memory Trim orchestration delegates native operations' `
    -Pattern 'SetProcessWorkingSetSize|K32GetProcessMemoryInfo|GetProcessTimes|PROCESS_SET_QUOTA|struct ProcessHandle|GlobalMemoryStatusEx|windows_sys|unsafe' `
    -Paths @('src/runtime/automation/memory_trim.rs')

Assert-NoSourceMatch `
    -Boundary 'Memory Trim remains irreversible and outside recovery ownership' `
    -Pattern 'RecoveryIntent|ProcessValue|record_process_change|baseline|managed|impl Drop' `
    -Paths @('src/control/memory_trim.rs')

Assert-NoSourceMatch `
    -Boundary 'manual Memory Trim is not retained as a delayed coalesced intent' `
    -Pattern 'memory_trim_now_requested' `
    -Paths @(
        'src/runtime/automation.rs',
        'src/runtime/automation/status.rs'
    )

Assert-NoUnexpectedWriter `
    -Mechanism 'thread priority' `
    -ApiPattern 'SetThreadPriority' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery(?:\\tests)?|platform\\windows\\thread_priority)\.rs:'

$recoverySource = Get-Content -LiteralPath 'src/backend/crash_recovery.rs' -Raw
if ($recoverySource -notmatch '(?m)^#\[cfg\(test\)\]\r?\nmod tests;\r?$') {
    throw 'Crash recovery native fixtures must remain in a cfg(test) module.'
}

Assert-SourceMatchCount `
    -Boundary 'single Thread Priority production adapter' `
    -Pattern 'SetThreadPriority\s*\(' `
    -Paths @('src/platform/windows/thread_priority.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Thread Priority controller owns identity and transactions without raw Win32' `
    -Pattern 'CreateToolhelp32Snapshot|Thread32First|Thread32Next|OpenThread|GetProcessIdOfThread|GetThreadPriority|GetThreadTimes|SetThreadPriority|windows_sys|unsafe' `
    -Paths @('src/control/thread_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'Thread Priority Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/thread_priority.rs', 'src/platform/windows/process_properties/thread_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Thread Priority feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_priority\(|struct AdjustedThread|struct ThreadHandle|SetThreadPriority' `
    -Paths @('src/features/priority_control/thread_priority.rs', 'src/runtime/automation/thread_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'Process List does not own Thread Priority mutation or restoration' `
    -Pattern 'quick_apply_thread_priority|thread_priority::apply_once|thread_priority::current_priority' `
    -Paths $processList

Assert-NoUnexpectedWriter `
    -Mechanism 'Dynamic Priority Boost' `
    -ApiPattern 'SetProcessPriorityBoost' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\dynamic_priority_boost)\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single Dynamic Priority Boost production adapter' `
    -Pattern 'SetProcessPriorityBoost\s*\(' `
    -Paths @('src/platform/windows/dynamic_priority_boost.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Dynamic Priority Boost controller owns transactions without raw Win32' `
    -Pattern 'GetProcessPriorityBoost|SetProcessPriorityBoost|windows_sys|unsafe' `
    -Paths @('src/control/dynamic_priority_boost.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Dynamic Priority Boost feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_boost_disabled\(|struct AdjustedProcess' `
    -Paths @('src/features/priority_control/dynamic_priority_boost.rs', 'src/runtime/automation/dynamic_priority_boost.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy Dynamic Priority Boost Adaptive Engine capability' `
    -Pattern 'previous_dynamic_priority_boost_disabled|applied_dynamic_priority_boost_disabled|disable_dynamic_priority_boost|GetProcessPriorityBoost|SetProcessPriorityBoost' `
    -Paths $adaptiveEngine

Assert-NoUnexpectedWriter `
    -Mechanism 'I/O priority' `
    -ApiPattern 'NtSetInformationProcess' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\io_priority)\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single I/O Priority production adapter declaration and call' `
    -Pattern 'NtSetInformationProcess\s*\(' `
    -Paths @('src/platform/windows/io_priority.rs') `
    -ExpectedCount 2

Assert-NoSourceMatch `
    -Boundary 'I/O Priority controller owns transactions without raw NT calls' `
    -Pattern 'Nt(?:Query|Set)InformationProcess|windows_sys|unsafe extern|unsafe \{' `
    -Paths @('src/control/io_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy I/O Priority feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_priority\(|struct AdjustedProcess|struct ProcessHandle|NtSetInformationProcess|record_process_change' `
    -Paths @('src/features/priority_control/io_priority.rs', 'src/runtime/automation/io_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'Process List does not own I/O Priority mutation or restoration' `
    -Pattern 'io_priority::apply_once|io_priority::current_priority|current_io_priority\(' `
    -Paths $processList

Assert-NoSourceMatch `
    -Boundary 'Adaptive Engine does not own an I/O Priority writer' `
    -Pattern 'previous_io_priority|applied_io_priority|set_io_priority|NtSetInformationProcess' `
    -Paths $adaptiveEngine

Assert-NoUnexpectedWriter `
    -Mechanism 'GPU scheduling priority' `
    -ApiPattern 'D3DKMTSetProcessSchedulingPriorityClass' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\gpu_priority)\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single GPU Priority production adapter call' `
    -Pattern 'D3DKMTSetProcessSchedulingPriorityClass\s*\(' `
    -Paths @('src/platform/windows/gpu_priority.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'GPU Priority controller owns transactions without raw WDK' `
    -Pattern 'D3DKMT(?:Get|Set)ProcessSchedulingPriorityClass|D3DKMT_SCHEDULINGPRIORITYCLASS|windows_sys|unsafe' `
    -Paths @('src/control/gpu_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'legacy GPU Priority feature restore owner' `
    -Pattern 'fn apply_once\(|fn current_priority\(|struct AdjustedProcess|struct ProcessHandle|D3DKMT(?:Get|Set)ProcessSchedulingPriorityClass|record_process_change' `
    -Paths @('src/features/priority_control/gpu_priority.rs', 'src/runtime/automation/gpu_priority.rs')

Assert-NoSourceMatch `
    -Boundary 'Process List does not own GPU Priority mutation or restoration' `
    -Pattern 'gpu_priority::apply_once|gpu_priority::current_priority|current_gpu_priority\(' `
    -Paths $processList

Assert-NoSourceMatch `
    -Boundary 'Adaptive Engine does not own a GPU Priority writer' `
    -Pattern 'previous_gpu_priority|applied_gpu_priority|set_gpu_priority|D3DKMTSetProcessSchedulingPriorityClass' `
    -Paths $adaptiveEngine

Assert-NoUnexpectedWriter `
    -Mechanism 'Processor Affinity (Hard)' `
    -ApiPattern 'SetProcessAffinityMask' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\cpu_allocation)\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'CPU Sets (Soft)' `
    -ApiPattern 'SetProcessDefaultCpuSets' `
    -AllowedLocationPattern '^(?:src\\(?:backend\\crash_recovery|platform\\windows\\cpu_allocation)|tests\\fixture_control\\mod)\.rs:'

Assert-NoSourceMatch `
    -Boundary 'recovery scenario driver cannot borrow raw Windows handles or native setters' `
    -Pattern 'unsafe\s*\{|OpenProcess|TerminateProcess|SetProcessDefaultCpuSets|AsRawHandle' `
    -Paths @('tests/recovery_smoke.rs')

Assert-SourceMatchCount `
    -Boundary 'recovery fixture seeds its own child CPU Set' `
    -Pattern 'SetProcessDefaultCpuSets\s*\(' `
    -Paths @('tests/fixture_control/mod.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Processor Affinity production adapter call' `
    -Pattern 'SetProcessAffinityMask\s*\(' `
    -Paths @('src/platform/windows/cpu_allocation.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single CPU Sets production adapter call' `
    -Pattern 'SetProcessDefaultCpuSets\s*\(' `
    -Paths @('src/platform/windows/cpu_allocation.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'CPU allocation coordinator owns arbitration without raw Windows APIs' `
    -Pattern 'GetProcessAffinityMask|SetProcessAffinityMask|GetProcessDefaultCpuSets|SetProcessDefaultCpuSets|GetSystemCpuSetInformation|SYSTEM_CPU_SET_INFORMATION|windows_sys|unsafe' `
    -Paths @('src/control/cpu_allocation.rs')

Assert-NoSourceMatch `
    -Boundary 'CPU allocation Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/cpu_allocation.rs', 'src/platform/windows/cpu_allocation/topology.rs',
        'src/platform/windows/cpu_set_inventory.rs', 'src/platform/windows/process_properties/affinity.rs')

Assert-NoSourceMatch `
    -Boundary 'CPU Allocation topology model contains no raw Windows APIs' `
    -Pattern 'windows_sys|unsafe|GetLogicalProcessorInformationEx' `
    -Paths @('src/cpu_topology.rs')

Assert-NoSourceMatch `
    -Boundary 'CPU Allocation policy does not parse native topology' `
    -Pattern 'GetLogicalProcessorInformationEx|SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX|PROCESSOR_RELATIONSHIP|GROUP_AFFINITY' `
    -Paths ($cpuAllocation + @('src/control/cpu_allocation.rs'))

Assert-NoSourceMatch `
    -Boundary 'legacy CPU allocation feature mutation or restore owner' `
    -Pattern 'SetProcessAffinityMask|SetProcessDefaultCpuSets|record_(?:affinity|cpu_sets)_change|previous_(?:affinity|cpu_sets)|applied_(?:affinity|cpu_sets)|adjusted_process_ids|struct AffinityAdjustment|struct AdjustedProcess' `
    -Paths ($cpuAllocation + $cpuLimiter + $adaptiveEngine)

Assert-NoUnexpectedWriter `
    -Mechanism 'Job Object information' `
    -ApiPattern 'SetInformationJobObject' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery(?:\\tests)?|platform\\windows\\(?:suspension|keep_running))\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single App Suspension production adapter call' `
    -Pattern 'SetInformationJobObject\s*\(' `
    -Paths @('src/platform/windows/suspension.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'shared Job Object adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/job.rs')

Assert-SourceMatchCount `
    -Boundary 'single App Suspension freeze-layout contract' `
    -Pattern 'struct JobObjectFreezeInformation' `
    -Paths @('src/platform/windows/suspension.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'App Suspension controller owns lifecycle without raw Job Object APIs' `
    -Pattern 'CreateJobObjectW|AssignProcessToJobObject|IsProcessInJob|SetInformationJobObject|SetLastError|JobObjectFreezeInformation|JOB_OBJECT_FREEZE_INFORMATION_CLASS|windows_sys' `
    -Paths @('src/control/suspension.rs')

Assert-SourceMatchCount `
    -Boundary 'single shared suspension handle thread-safety contract' `
    -Pattern 'unsafe impl Send for WindowsSuspensionHandle' `
    -Paths @('src/control/suspension.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'App Suspension Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/suspension.rs')

Assert-NoUnexpectedWriter `
    -Mechanism 'CPU Limiter waitable timer' `
    -ApiPattern '\b(?:CreateWaitableTimerExW|SetWaitableTimer(?:Ex)?|CancelWaitableTimer|WaitForMultipleObjects(?:Ex)?)\b' `
    -AllowedLocationPattern '^src\\platform\\windows\\cpu_limiter\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'Windows message-loop wait' `
    -ApiPattern '\bMsgWaitForMultipleObjects(?:Ex)?\b' `
    -AllowedLocationPattern '^src\\platform\\windows\\message_loop\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'CPU Limiter thread suspension' `
    -ApiPattern '(?:PssCaptureSnapshot|PssWalkSnapshot|SuspendThread)\s*(?:,|\()' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery|platform\\windows\\thread_suspension)\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'thread resumption' `
    -ApiPattern 'ResumeThread\s*(?:,|\()' `
    -AllowedLocationPattern '^src\\(?:backend\\crash_recovery(?:\\tests)?|platform\\windows\\(?:thread_suspension|process_restart|keep_running))\.rs:'

Assert-SourceMatchCount `
    -Boundary 'restart resumes only its prepared primary thread' `
    -Pattern 'ResumeThread\s*\(' `
    -Paths @('src/platform/windows/process_restart.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'CPU Limiter policy uses only the typed thread-suspension adapter' `
    -Pattern '(?:PssCaptureSnapshot|PssWalkSnapshot|SuspendThread|ResumeThread)\s*\(' `
    -Paths ($cpuLimiter + @(
        'src/control/cpu_limiter.rs',
        'src/control/cpu_limiter/thread_fallback.rs'
    ))

Assert-NoSourceMatch `
    -Boundary 'CPU Limiter controller owns timing without raw Win32' `
    -Pattern 'CreateWaitableTimerExW|SetWaitableTimer|CancelWaitableTimer|WaitForMultipleObjects|windows_sys|unsafe' `
    -Paths @('src/control/cpu_limiter.rs')

Assert-NoSourceMatch `
    -Boundary 'App Suspension feature and UI layers do not own mutation or restoration' `
    -Pattern 'SetInformationJobObject|ProcessFreezer|record_suspended_job|forget_suspended_job|app_suspension_(?:freeze_requests|process_requests)' `
    -Paths (@(
        'src/features/watchdog/app_suspension.rs',
        'src/features/watchdog/app_suspension',
        'src/runtime/automation/app_suspension.rs',
        'src/runtime/automation/app_suspension',
        'src/ui/watchdog/suspension.rs',
        'src/runtime/automation.rs',
        'src/runtime/automation/status.rs'
    ) + $processList)

Assert-NoUnexpectedWriter `
    -Mechanism 'TCP data counter enrollment' `
    -ApiPattern 'SetPerTcp6?ConnectionEStats' `
    -AllowedLocationPattern '^src\\platform\\windows\\tcp_statistics\.rs:'

foreach ($setter in @('SetPerTcpConnectionEStats', 'SetPerTcp6ConnectionEStats')) {
    Assert-SourceMatchCount `
        -Boundary "single $setter enrollment call" `
        -Pattern "$setter\s*\(" `
        -Paths @('src/platform/windows/tcp_statistics.rs') `
        -ExpectedCount 1
}

Assert-NoUnexpectedWriter `
    -Mechanism 'Timer Resolution' `
    -ApiPattern 'timeBeginPeriod|timeEndPeriod' `
    -AllowedLocationPattern '^src\\platform\\windows\\timer_resolution\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single Timer Resolution begin adapter call' `
    -Pattern 'unsafe \{ time_begin_period\s*\(' `
    -Paths @('src/platform/windows/timer_resolution.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Timer Resolution end adapter call' `
    -Pattern 'unsafe \{ time_end_period\s*\(' `
    -Paths @('src/platform/windows/timer_resolution.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Timer Resolution platform contract' `
    -Pattern 'trait TimerResolutionPlatform' `
    -Paths @('src/platform/windows/timer_resolution.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Timer Resolution controller owns lifecycle without raw WinMM' `
    -Pattern 'timeGetDevCaps|timeBeginPeriod|timeEndPeriod|link\(name = "winmm"\)' `
    -Paths @('src/control/timer_resolution.rs')

Assert-NoSourceMatch `
    -Boundary 'Timer Resolution feature remains policy-only' `
    -Pattern 'timeGetDevCaps|timeBeginPeriod|timeEndPeriod|impl Drop' `
    -Paths @('src/features/advanced_controls/timer_resolution.rs')

Assert-NoSourceMatch `
    -Boundary 'Timer Resolution remains process-lifetime state outside crash recovery' `
    -Pattern 'RecoveryIntent|ProcessValue|record_process_change|baseline|managed' `
    -Paths @('src/control/timer_resolution.rs')

Assert-NoUnexpectedWriter `
    -Mechanism 'Sleep Prevention requests' `
    -ApiPattern 'PowerCreateRequest|PowerSetRequest|PowerClearRequest' `
    -AllowedLocationPattern '^src\\platform\\windows\\sleep_prevention\.rs:'

Assert-NoSourceMatch `
    -Boundary 'Sleep Prevention controller owns lifecycle without raw Win32' `
    -Pattern 'PowerCreateRequest|PowerSetRequest|PowerClearRequest|windows_sys|unsafe' `
    -Paths @('src/control/sleep_prevention.rs')

Assert-NoSourceMatch `
    -Boundary 'Sleep Prevention Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/sleep_prevention.rs')

Assert-SourceMatchCount `
    -Boundary 'single shared process-control mutation-acquisition OpenProcess adapter call' `
    -Pattern 'unsafe \{ OpenProcess\s*\(' `
    -Paths @('src/platform/windows/process.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single shared process-control access contract' `
    -Pattern 'enum ProcessAccess' `
    -Paths @('src/platform/windows/process.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'typed process-control validation owns no raw Win32 acquisition' `
    -Pattern 'windows_sys|unsafe|GetCurrentProcessId|PROCESS_[A-Z_]+' `
    -Paths @('src/control/process.rs')

Assert-NoSourceMatch `
    -Boundary 'shared process-control adapter imports no feature or control policy' `
    -Pattern 'crate::(?:control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/process.rs')

Assert-NoUnexpectedWriter `
    -Mechanism 'Memory Trim' `
    -ApiPattern 'SetProcessWorkingSetSize' `
    -AllowedLocationPattern '^src\\platform\\windows\\memory_trim\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'process termination' `
    -ApiPattern 'TerminateProcess' `
    -AllowedLocationPattern '^(?:src\\platform\\windows\\(?:process_termination|keep_running)|tests\\fixture_control\\mod)\.rs:'

Assert-SourceMatchCount `
    -Boundary 'recovery fixture terminates its owned helper during cleanup or drop' `
    -Pattern 'TerminateProcess\s*\(' `
    -Paths @('tests/fixture_control/mod.rs') `
    -ExpectedCount 2

Assert-SourceMatchCount `
    -Boundary 'single process termination production adapter call' `
    -Pattern 'TerminateProcess\s*\(' `
    -Paths @('src/platform/windows/process_termination.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'process termination controller owns batch semantics without raw Win32' `
    -Pattern 'TerminateProcess|windows_sys|unsafe' `
    -Paths @('src/control/process_termination.rs')

Assert-NoSourceMatch `
    -Boundary 'process query and UI layers do not own termination mutation' `
    -Pattern 'TerminateProcess|fn terminate_process|fn terminate_process_trees' `
    -Paths (@('src/foreground/process_list.rs') + $processList)

Assert-NoSourceMatch `
    -Boundary 'process termination remains irreversible and outside recovery ownership' `
    -Pattern 'RecoveryIntent|ProcessValue|record_process_change|baseline|managed|impl Drop' `
    -Paths @('src/control/process_termination.rs')

Assert-NoUnexpectedWriter `
    -Mechanism 'power-plan writes' `
    -ApiPattern 'Power(SetActiveScheme|DuplicateScheme|DeleteScheme|WriteACValueIndex|WriteDCValueIndex|WriteFriendlyName|WriteDescription)' `
    -AllowedLocationPattern '^src\\platform\\windows\\power_plan\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single active power-plan production adapter call' `
    -Pattern 'PowerSetActiveScheme\s*\(' `
    -Paths @('src/platform/windows/power_plan.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single adaptive power-plan duplicate adapter call' `
    -Pattern 'PowerDuplicateScheme\s*\(' `
    -Paths @('src/platform/windows/power_plan.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single power-plan deletion adapter call' `
    -Pattern 'PowerDeleteScheme\s*\(' `
    -Paths @('src/platform/windows/power_plan.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single A/C processor-setting adapter call' `
    -Pattern 'PowerWriteACValueIndex\s*\(null_mut' `
    -Paths @('src/platform/windows/power_plan.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single battery processor-setting adapter call' `
    -Pattern 'PowerWriteDCValueIndex\s*\(null_mut' `
    -Paths @('src/platform/windows/power_plan.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'power-plan domain facade owns no raw Windows APIs' `
    -Pattern 'windows_sys|unsafe|PowerSetActiveScheme|PowerDuplicateScheme|PowerDeleteScheme|PowerWriteACValueIndex|PowerWriteDCValueIndex|PowerWriteFriendlyName|PowerWriteDescription|PowerReadACValueIndex|PowerReadDCValueIndex|PowerEnumerate|PowerGetActiveScheme|PowerRegisterForEffectivePowerModeNotifications' `
    -Paths @('src/power/powercfg.rs')

Assert-NoSourceMatch `
    -Boundary 'power-plan Windows adapter imports no policy or application layer' `
    -Pattern 'crate::(?:application|control|features|foreground|rules|ui)' `
    -Paths @('src/platform/windows/power_plan.rs', 'src/platform/windows/effective_power_mode.rs')

Assert-NoSourceMatch `
    -Boundary 'UI contains no automatic power-plan decision or recovery mutation' `
    -Pattern 'record_power_plan_change|\bdecide\(|power::[^;]*\bset_active\b' `
    -Paths $frontEnd

Assert-SourceMatchCount `
    -Boundary 'Advanced Power Plan Tuning applies through one staged Control adapter' `
    -Pattern 'apply_processor_power_values_staged\(' `
    -Paths @('src/control/power_plan_tuning.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'UI does not own Advanced Power Plan Tuning persistence' `
    -Pattern 'apply_processor_power_values|read_processor_power_values|read_plan_personality' `
    -Paths $frontEnd

Assert-NoSourceMatch `
    -Boundary 'persistent Advanced Power Plan Tuning stays outside recovery ownership' `
    -Pattern 'RecoveryIntent|record_power_plan_change|baseline|managed|impl Drop' `
    -Paths @('src/application/advanced_power_plan_tuning.rs', 'src/control/power_plan_tuning.rs')

Assert-SourceMatchCount `
    -Boundary 'ordinary power-plan decisions reconcile through RuntimeCore once' `
    -Pattern '\bdecide\(' `
    -Paths @('src/runtime/automation/runner.rs', 'src/runtime/automation/runner') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'PowerPlanController owns the production recovery-journal switch adapter' `
    -Pattern 'record_power_plan_change\(original_guid, expected_guid\)' `
    -Paths @('src/control/power_plan.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'UI does not own input-hook lifecycle' `
    -Pattern '\bInputHook\b|InputHook::install' `
    -Paths $frontEnd

Assert-SourceMatchCount `
    -Boundary 'RuntimeHandle owns the single input-hook installation site' `
    -Pattern 'InputHook::install\(' `
    -Paths @('src/runtime/automation.rs') `
    -ExpectedCount 1

Assert-NoUnexpectedWriter `
    -Mechanism 'concrete persistent power and priority stores are wired by Host' `
    -ApiPattern 'Windows(?:Win32PrioritySeparation|AdvancedPowerPlanTuning)Store' `
    -AllowedLocationPattern '^src\\(?:main|control\\(?:power_plan_tuning|win32_priority_separation)|tests\\power_plan_tuning)\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'Windows registry access' `
    -ApiPattern '\bwinreg\b' `
    -AllowedLocationPattern '^src\\(?:backend\\startup|control\\(?:win32_priority_separation|process_priority_at_launch(?:\\tests)?))\.rs:'

Assert-NoUnexpectedWriter `
    -Mechanism 'Win32 Priority Separation registry writes' `
    -ApiPattern 'write_registry_dword_(root|create_root)|set_value\(PRIORITY_SEPARATION_(BACKUP_)?VALUE|(?:PRIORITY_CONTROL_SUB_KEY|WINDERUST_REGISTRY_SUB_KEY), KEY_WRITE' `
    -AllowedLocationPattern '^src\\control\\win32_priority_separation\.rs:'

Assert-SourceMatchCount `
    -Boundary 'single Win32 Priority Separation machine write' `
    -Pattern 'set_value\(PRIORITY_SEPARATION_VALUE,' `
    -Paths @('src/control/win32_priority_separation.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single Win32 Priority Separation backup write' `
    -Pattern 'set_value\(PRIORITY_SEPARATION_BACKUP_VALUE,' `
    -Paths @('src/control/win32_priority_separation.rs') `
    -ExpectedCount 1

Assert-NoUnexpectedWriter `
    -Mechanism 'Process Priority at Launch transaction' `
    -ApiPattern 'create_subkey_transacted_with_flags\(|set_value\(\x22(FilterFullPath|UseFilter)\x22' `
    -AllowedLocationPattern '^src\\control\\process_priority_at_launch(\\tests)?\.rs:'

Assert-NoSourceMatch `
    -Boundary 'UI does not own Win32 Priority Separation registry access' `
    -Pattern 'HKEY_LOCAL_MACHINE|write_registry_dword_(?:root|create_root)|(?:read|write|ensure)_win32_priority_separation(?:_backup|_with_status)?\(' `
    -Paths $frontEnd

Assert-NoSourceMatch `
    -Boundary 'persistent Win32 Priority Separation stays outside recovery ownership' `
    -Pattern 'RecoveryIntent|record_process_change|record_power_plan_change|baseline|managed|impl Drop' `
    -Paths @('src/application/win32_priority_separation.rs', 'src/control/win32_priority_separation.rs')

Assert-NoUnexpectedWriter `
    -Mechanism 'startup registration' `
    -ApiPattern 'create_subkey\(RUN_KEY\)|set_value\(VALUE_NAME|delete_value\(VALUE_NAME' `
    -AllowedLocationPattern '^src\\backend\\startup\.rs:'

Assert-SourceMatchCount `
    -Boundary 'startup registration is applied through one Host binding' `
    -Pattern 'startup::set_startup_with_windows\(' `
    -Paths @('src/windows_settings.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'UI does not own settings coordination or startup registration' `
    -Pattern 'SettingsCoordinator|SettingsDraft|set_startup_with_windows' `
    -Paths $frontEnd

Assert-NoUnexpectedWriter `
    -Mechanism 'persisted settings I/O' `
    -ApiPattern 'config::storage::(load|save|import_toml_from|export_toml_to)' `
    -AllowedLocationPattern '^src\\application\\settings(?:\\tests)?\.rs:'

$settingsCoordinatorSource = Get-Content -LiteralPath 'src/application/settings.rs' -Raw
if ($settingsCoordinatorSource -notmatch '(?m)^#\[cfg\(test\)\]\r?\nmod tests;\r?$') {
    throw 'Settings coordinator fixtures must remain in a cfg(test) module.'
}

$automationScheduling = @(
    'src/runtime/automation.rs',
    'src/runtime/automation/priority_dispatch.rs',
    'src/runtime/automation/priority_plan.rs',
    'src/runtime/automation/refresh_plan.rs',
    'src/runtime/automation/requirements.rs',
    'src/runtime/automation/source_policy.rs',
    'src/runtime/automation/wake_schedule.rs'
)
$runtimeObservationConsumers = $automationScheduling + @(
    'src/runtime/automation/runner.rs',
    'src/runtime/automation/runner',
    'src/features'
)
Assert-NoSourceMatch `
    -Boundary 'runtime feature consumers use CycleObservations instead of raw process/window collectors' `
    -Pattern '(^|[^A-Za-z0-9_.])(list_process_entries|list_catalog_process_entries|list_processes_with_paths|observe_process_metadata|foreground_process(_id)?|visible_window_process_ids|top_level_window_process_ids|process_from_id)\(' `
    -Paths $runtimeObservationConsumers

Assert-NoSourceMatch `
    -Boundary 'outer automation deadlines are owned by RefreshScheduler' `
    -Pattern 'let\s+mut\s+next_' `
    -Paths $automationScheduling

Assert-SourceMatchCount `
    -Boundary 'one pass-local CycleObservations instance is created by the worker loop' `
    -Pattern 'CycleObservations::default\(\)' `
    -Paths $automationScheduling `
    -ExpectedCount 1

# The front end owns UI state and subscriptions. RuntimeHandle owns automation access.
Assert-SourceMatchCount `
    -Boundary 'Process List uses the display catalog for GPU sampling' `
    -Pattern 'list_processes_for_display\(\)' `
    -Paths @('src/application/process_list_values/sampling.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'Confirmed tree refresh retains its own Toolhelp enumeration' `
    -Pattern 'list_processes_with_paths\(\)' `
    -Paths @('src/application/process_list_values/commands.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'Process List owns one resource sampling call' `
    -Pattern 'sample_process_resources\(' `
    -Paths $processList `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'the executable picker owns one Process Catalog candidate collection' `
    -Pattern '^\s*candidates:\s*Option<Result<Vec<ProcessCandidateInfo>, String>>,' `
    -Paths @('src/ui/rule_picker.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'runtime and control layers do not depend on front-end models or UI frameworks' `
    -Pattern 'crate::ui|\bcpui::|ProcessCatalogModel|ProcessListModel|DashboardModel|UpdateModel|ShellModel' `
    -Paths @('src/control', 'src/runtime')

Assert-NoSourceMatch `
    -Boundary 'Dashboard keeps native sampling handles on its worker' `
    -Pattern '\b(?:CpuUsageMonitor|DiskUsageMonitor|IoUsageMonitor|NetworkUsageMonitor)\b|unsafe impl Send' `
    -Paths (@('src/ui/dashboard.rs') + $workspacePaths)

Assert-SourceMatchCount `
    -Boundary 'one telemetry worker creates the native Dashboard sampler' `
    -Pattern 'DashboardMetrics::default\(\)' `
    -Paths $frontEnd `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'navigation remains a UI projection without Windows mutation or runtime lifecycle' `
    -Pattern 'RuntimeHandle|RuntimeCore|windows_sys|unsafe|crate::control|crate::platform' `
    -Paths @('src/application/navigation.rs', 'src/ui/search.rs')

Assert-SourceMatchCount `
    -Boundary 'runtime snapshot retains one shared feature-status segment' `
    -Pattern '^\s*pub feature_status:\s*Arc<RuntimeFeatureStatus>,' `
    -Paths @('src/runtime/automation.rs') `
    -ExpectedCount 1

$workspaceSource = Get-Content -LiteralPath 'src/ui/workspace.rs' -Encoding utf8 -Raw
$workspaceFields = [regex]::Match($workspaceSource, '(?ms)^struct Workspace\s*\{(.*?)^\}').Groups[1].Value
foreach ($fieldType in @('SettingsEditor', 'Page', 'WorkspaceStatus', 'Session', 'process_list::LiveList', 'dashboard::Dashboard', 'settings_pages::Editor')) {
    if ([regex]::Matches($workspaceFields, "(?m)^\s*\w+:\s*$fieldType,").Count -ne 1) {
        throw "CPUI Workspace must own exactly one $fieldType field."
    }
    Write-Host "Architecture ownership gate passed: CPUI Workspace owns one $fieldType"
}

Assert-NoSourceMatch `
    -Boundary 'Workspace does not mirror Process List or Dashboard state' `
    -Pattern '^\s*(?:process_resource_samples|process_resource_usage|hide_inaccessible|expanded_groups|selected_process_id|process_details|cpu_usage|cpu_usage_history|memory_usage|memory_usage_history|io_usage|io_usage_history|network_usage|network_usage_history)\s*:' `
    -Paths $workspacePaths

Assert-NoSourceMatch `
    -Boundary 'Workspace does not mirror update responses or individual runtime feature snapshots' `
    -Pattern '^\s*(?:pending_check|release|update_failed|startup_checked|efficiency_mode_status|app_suspension_status|cpu_limiter_status|cpu_sets_soft_status|processor_affinity_hard_status|by_running_app_status|adaptive_engine_process_status|process_priority_status|thread_priority_status|dynamic_priority_boost_status|io_priority_status|gpu_priority_status|memory_priority_status|memory_trim_status|timer_resolution_status)\s*:' `
    -Paths $workspacePaths

Assert-NoSourceMatch `
    -Boundary 'front-end process and power controls do not bypass shared runtime and controllers' `
    -Pattern 'SetPriorityClass|SetThreadPriority|SetProcessInformation|SetProcessAffinityMask|SetProcessDefaultCpuSets|SetInformationJobObject|SuspendThread|ResumeThread|TerminateProcess|PowerSetActiveScheme|PowerWrite(?:AC|DC)ValueIndex|unsafe' `
    -Paths (@(
        'src/ui/watchdog.rs', 'src/ui/watchdog', 'src/ui/cpu_pages.rs', 'src/ui/cpu_pages',
        'src/ui/priority_pages.rs', 'src/ui/power_pages.rs', 'src/ui/power_pages',
        'src/ui/advanced_controls.rs', 'src/ui/advanced_power_plan.rs'
    ) + $workspacePaths + $processList)

Assert-SourceMatchCount `
    -Boundary 'single RuntimeHandle lifecycle facade' `
    -Pattern '^pub struct RuntimeHandle\s*\{' `
    -Paths @('src/runtime/automation.rs') `
    -ExpectedCount 1

Assert-SourceMatchCount `
    -Boundary 'single RuntimeCore automation composition root' `
    -Pattern '^pub\(super\) struct RuntimeCore\s*\{' `
    -Paths @('src/runtime/automation/runner.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'legacy automation owner names are deleted' `
    -Pattern 'BackgroundAutomation|HiddenAutomationRunner' `
    -Paths @('src')

Assert-NoSourceMatch `
    -Boundary 'legacy Process List restoration closures are deleted' `
    -Pattern 'process_quick_action_restore|process_efficiency_mode_overrides|quick_apply_(?:process|thread|io|gpu|memory)_priority' `
    -Paths $frontEnd

Assert-NoSourceMatch `
    -Boundary 'feature and UI layers do not own crash-recovery protocol state' `
    -Pattern 'RecoveryEntry|RecoveryCommand|RecoveryIntent|record_(?:process|thread_priority|power_plan|suspended_job)_change' `
    -Paths (@('src/features') + $frontEnd)

Assert-NoSourceMatch `
    -Boundary 'Instance Limits remains observational without process mutation or launch' `
    -Pattern 'TerminateProcess|CreateProcessW|ResumeThread|SuspendThread|AdjustTokenPrivileges|SetProcessInformation|RecoveryIntent|record_process_change' `
    -Paths @('src/platform/windows/instance_limits.rs', 'src/control/instance_limits.rs', 'src/features/watchdog/instance_limits.rs', 'src/runtime/automation/instance_limits.rs', 'src/ui/watchdog.rs')

Assert-NoSourceMatch `
    -Boundary 'Instance Limits Windows adapter imports no policy layer' `
    -Pattern 'crate::(?:control|features|config|foreground|rules|ui)' `
    -Paths @('src/platform/windows/instance_limits.rs', 'src/platform/windows/basic_snapshot.rs')

Assert-SourceMatchCount `
    -Boundary 'Instance Balancing retains its independent Toolhelp snapshot' `
    -Pattern 'Catalog::Placement => toolhelp_catalog\(\)\?' `
    -Paths @('src/platform/windows/instance_limits.rs') `
    -ExpectedCount 1

Assert-NoSourceMatch `
    -Boundary 'Instance Limits incident policy contains no raw Windows calls' `
    -Pattern 'windows_sys|unsafe|crate::platform' `
    -Paths @('src/features/watchdog/instance_limits.rs')

Assert-NoSourceMatch `
    -Boundary 'Instance Balancing planning and qualification remain pure policy' `
    -Pattern 'windows_sys|windows::|unsafe\s*\{|crate::platform|apply_policy_claim|record_process_change' `
    -Paths @('src/features/cpu_control/instance_balancing.rs', 'src/features/cpu_control/instance_balancing/policy.rs')

Assert-NoSourceMatch `
    -Boundary 'Instance Balancing orchestrates only through shared allocation and observation controls' `
    -Pattern 'windows_sys|windows::|unsafe\s*\{|crate::platform|AdjustTokenPrivileges|CreateProcessW|TerminateProcess|SetProcessDefaultCpuSets|SetProcessAffinityMask' `
    -Paths @('src/runtime/automation/instance_balancing.rs')

if ($env:GITHUB_ACTIONS -eq 'true' -and $BaseCommit -cnotmatch '^[0-9a-f]{40}(,[0-9a-f]{40})*$') {
    throw 'CI must select a verified architecture baseline before starting the check.'
}
if (-not $BaseCommit) { $BaseCommit = (Get-Content -Raw scripts/architecture/reviewed-base.txt).Trim() }
$revisions = $BaseCommit.Split(',')
$base = & git rev-parse --verify --end-of-options "$($revisions[0])^{commit}"
if ($LASTEXITCODE -ne 0) { throw "Missing architecture base $BaseCommit." }
$revisions[0] = $base

New-Item -ItemType Directory -Path target/architecture -Force | Out-Null
$base | Set-Content -Encoding ascii target/architecture/base.commit
$revisions | Set-Content -Encoding ascii target/architecture/comparisons.txt
& "$PSScriptRoot/architecture/tests/baseline.ps1"

$manifest = 'scripts/architecture/Cargo.toml'
$toolArgs = @('--locked', '--manifest-path', $manifest, '--target-dir', 'target/architecture-tool')
& cargo fmt --manifest-path $manifest -- --check
if ($LASTEXITCODE -ne 0) { throw 'Architecture checker formatting failed.' }
& cargo clippy @toolArgs --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { throw 'Architecture checker lint failed.' }
& cargo test @toolArgs | Tee-Object -FilePath target/architecture/checker-tests.txt
if ($LASTEXITCODE -ne 0) { throw 'Architecture negative fixtures failed.' }
& cargo run @toolArgs -- @revisions
if ($LASTEXITCODE -ne 0) { throw 'Package, logical dependency or ownership check failed.' }

Write-Host 'All architecture ownership gates passed.'

# Successful negative searches return 1; do not propagate that as a CI failure.
exit 0
