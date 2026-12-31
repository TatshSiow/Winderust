//! Logical owners apply to both sides of a reference, even in the same crate.
//! Paths are module or symbol prefixes. More specific assignments win.
const MAP: &[(&str, &str)] = &[
    ("action_log", "model"),
    ("action_log::ActionLog", "runtime"),
    ("activity", "winread"),
    ("activity::input_tracker", "observe"),
    ("activity::input_hook", "runtime"),
    ("application", "app"),
    ("application::settings::SettingsRevision", "model"),
    ("application::settings::RuntimeSettingsSnapshot", "model"),
    ("application::settings::AutoExclusionPatch", "model"),
    ("backend", "control"),
    ("backend::audio_activity", "winread"),
    ("backend::crash_recovery::watchdog_pid", "winread"),
    ("backend::dashboard_metrics", "winread"),
    ("backend::power_source", "winread"),
    ("backend::win_util", "winread"),
    ("backend::process_icon", "desktop"),
    ("backend::tray", "desktop"),
    ("backend::windows_events", "runtime"),
    ("backend::update_checker", "app"),
    ("backend::diagnostics", "host"),
    ("backend::privilege", "host"),
    ("benchmark", "host"),
    ("bottleneck_classifier", "policy"),
    ("cli", "host"),
    ("config", "model"),
    ("config::storage", "app"),
    ("control", "control"),
    ("cpu", "winread"),
    ("cpu_topology", "model"),
    ("features", "policy"),
    ("foreground", "winread"),
    ("foreground::process_list::ProtectedProcesses", "observe"),
    ("memory_trim_values", "model"),
    ("memory_units", "model"),
    ("metric_values", "model"),
    ("platform::windows", "winread"),
    ("platform", "winread"),
    ("platform::windows::appearance", "desktop"),
    ("platform::windows::menu_theme", "desktop"),
    ("platform::windows::window_dpi", "desktop"),
    ("platform::windows::message_loop", "runtime"),
    ("platform::windows::interrupt_timing::worker_pid", "winread"),
    ("platform::windows::thread_priority::inventory", "winread"),
    ("platform::windows::cpu_allocation::topology", "winread"),
    ("power", "model"),
    ("power::powercfg", "control"),
    ("process_values", "model"),
    ("rules", "policy"),
    ("runtime", "runtime"),
    ("runtime::observations", "observe"),
    ("ui", "desktop"),
    ("build_script", "host"),
    ("tests", "host"),
    ("recovery_smoke", "host"),
    ("recovery_smoke::fixture_control", "control"),
    ("recovery_smoke_driver", "host"),
    ("windows_settings", "host"),
];

const WRITE_ADAPTERS: &[&str] = &[
    "cpu_allocation",
    "cpu_limiter",
    "dynamic_priority_boost",
    "gpu_priority",
    "interrupt_timing",
    "io_priority",
    "job",
    "keep_running",
    "memory_priority",
    "memory_trim",
    "power_plan",
    "priority_efficiency",
    "process_command",
    "process_restart",
    "process_termination",
    "self_power",
    "sleep_prevention",
    "suspension",
    "tcp_statistics",
    "thread_priority",
    "thread_suspension",
    "timer_resolution",
];

pub fn owner(path: &str) -> &'static str {
    if path.is_empty() {
        return "host";
    }
    if let Some(adapter) = path.strip_prefix("platform::windows::") {
        if WRITE_ADAPTERS.contains(&adapter.split("::").next().unwrap())
            && !adapter.starts_with("thread_priority::inventory")
            && !adapter.starts_with("interrupt_timing::worker_pid")
            && !adapter.starts_with("cpu_allocation::topology")
        {
            return "control";
        }
    }
    MAP.iter()
        .filter(|(prefix, _)| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with("::"))
        })
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, name)| *name)
        .unwrap_or_else(|| panic!("unmapped source module {path}"))
}

pub fn allowed(from: &str, to: &str) -> bool {
    if from == to {
        return true;
    }
    let deps: &[&str] = match from {
        "model" => &[],
        "observe" => &["model"],
        "policy" | "winread" => &["model", "observe"],
        "control" => &["model", "winread"],
        "runtime" => &["model", "observe", "policy", "winread", "control"],
        "app" => &["model", "observe", "policy", "winread", "runtime"],
        "desktop" => &["model", "app"],
        "host" => &["model", "desktop", "app", "runtime", "control", "winread"],
        _ => panic!("unknown owner {from}"),
    };
    deps.contains(&to)
}

pub fn milestone(owner: &str) -> u8 {
    match owner {
        "model" => 2,
        "observe" | "winread" => 5,
        "policy" | "control" => 6,
        "runtime" => 7,
        "host" | "app" | "desktop" => 8,
        _ => unreachable!(),
    }
}

// Classify resolved std paths, never a bare method name such as `exists`.
// Pure path manipulation, clock values and compile-time constants stay usable.
pub fn model_os_access(path: &str) -> bool {
    let Some(path) = path.strip_prefix("std::") else {
        return false;
    };
    let (module, item) = path.split_once("::").unwrap_or((path, ""));
    match module {
        "fs" | "thread" => true,
        "env" => item != "consts" && !item.starts_with("consts::"),
        "net" => matches!(
            item.split("::").next(),
            Some("TcpStream" | "TcpListener" | "UdpSocket" | "ToSocketAddrs")
        ),
        "process" => matches!(
            item.split("::").next(),
            Some("Command" | "Child" | "id" | "exit" | "abort")
        ),
        "io" => matches!(item, "stdin" | "stdout" | "stderr" | "Error::last_os_error"),
        "time" => matches!(
            item,
            "Instant::now" | "SystemTime::now" | "Instant::elapsed" | "SystemTime::elapsed"
        ),
        "path" => {
            matches!(item, "absolute" | "exists")
                || matches!(
                    item.split_once("::"),
                    Some((
                        "Path" | "PathBuf",
                        "exists"
                            | "try_exists"
                            | "is_file"
                            | "is_dir"
                            | "is_symlink"
                            | "canonicalize"
                            | "metadata"
                            | "symlink_metadata"
                            | "read_dir"
                            | "read_link"
                    ))
                )
        }
        _ => false,
    }
}

// Host starts the client and Runtime observes availability. Only Control
// can create, settle or discard entries in its recovery journal.
pub fn recovery_mutation(path: &str) -> bool {
    let Some(member) = path.strip_prefix("backend::crash_recovery::") else {
        return false;
    };
    member.starts_with("record_")
        || member.starts_with("forget_")
        || matches!(
            member.split("::").next(),
            Some("RecoveryIntent" | "DeferredRecoveryIntent" | "ProcessValue")
        )
}

// Also inspect resolved aliases. The PowerShell gate restricts the precise
// adapter files and covers raw declarations outside the bindings.
pub fn managed_writer(path: &str) -> bool {
    matches!(
        path.rsplit("::").next().unwrap(),
        "SetPriorityClass"
            | "SetProcessInformation"
            | "SetThreadPriority"
            | "SetProcessPriorityBoost"
            | "NtSetInformationProcess"
            | "D3DKMTSetProcessSchedulingPriorityClass"
            | "SetProcessAffinityMask"
            | "SetProcessDefaultCpuSets"
            | "SetInformationJobObject"
            | "SetPerTcpConnectionEStats"
            | "SetPerTcp6ConnectionEStats"
            | "SuspendThread"
            | "ResumeThread"
            | "timeBeginPeriod"
            | "timeEndPeriod"
            | "PowerCreateRequest"
            | "PowerSetRequest"
            | "PowerClearRequest"
            | "SetProcessWorkingSetSize"
            | "TerminateProcess"
            | "PowerSetActiveScheme"
            | "PowerDuplicateScheme"
            | "PowerDeleteScheme"
            | "PowerWriteACValueIndex"
            | "PowerWriteDCValueIndex"
            | "PowerWriteFriendlyName"
            | "PowerWriteDescription"
            | "StartTraceW"
            | "ControlTraceW"
    )
}

// Keep one declaration of each production resource owner. Restrict its home
// too, so replacing the sole declaration in another layer is also rejected.
pub const OWNERS: &[(&str, &str)] = &[
    ("RuntimeHandle", "runtime::automation"),
    ("RuntimeCore", "runtime::automation::runner"),
    ("RefreshScheduler", "runtime::scheduler"),
    ("CycleObservations", "runtime::observations"),
    ("SettingsCoordinator", "application::settings"),
    ("InterruptTimingCapture", "application::interrupt_timing"),
    ("WorkerReservation", "platform::windows::interrupt_timing"),
    ("LeaseGuard", "platform::windows::interrupt_timing::lease"),
    ("RecoveryClient", "backend::crash_recovery"),
    ("RecoveryRuntime", "backend::crash_recovery"),
    ("CommittedJournal", "backend::crash_recovery::journal"),
    ("SelfPowerController", "backend::self_power"),
    ("CpuAllocationCoordinator", "control::cpu_allocation"),
    ("CpuLimiterController", "control::cpu_limiter"),
    (
        "PriorityEfficiencyController",
        "control::priority_efficiency",
    ),
    ("ThreadPriorityController", "control::thread_priority"),
    (
        "DynamicPriorityBoostController",
        "control::dynamic_priority_boost",
    ),
    ("GpuPriorityController", "control::gpu_priority"),
    ("IoPriorityController", "control::io_priority"),
    ("MemoryPriorityController", "control::memory_priority"),
    ("MemoryTrimController", "control::memory_trim"),
    ("PowerPlanController", "control::power_plan"),
    (
        "ProcessTerminationController",
        "control::process_termination",
    ),
    ("SleepPreventionController", "control::sleep_prevention"),
    ("SuspensionController", "control::suspension"),
    ("TimerResolutionController", "control::timer_resolution"),
];
