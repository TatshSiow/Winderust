use std::{
    collections::{BTreeSet, VecDeque},
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rust_i18n::t;

use crate::{
    action_log::{ActionLog, ActionLogEntry, ActionLogSummaries},
    activity::{
        input_hook::InputHook,
        input_tracker::{InputActivityTracker, InputHookConfig, InputHookEvents},
        ControllerActivityDetector, CONTROLLER_ACTIVITY_POLL_INTERVAL,
    },
    application::settings::{AutoExclusionPatch, RuntimeSettingsSnapshot, SettingsRevision},
    config::{
        AccentColorSource, AppThemeMode, CpuAllocationSettings, PowerSourceProfile,
        ProcessDynamicPriorityBoostSetting, ProcessGpuPriority, ProcessIoPriority,
        ProcessMemoryPriority, ProcessPrioritySetting, ProcessThreadPrioritySetting, Settings,
        CHECK_INTERVAL_MAX_MS, CHECK_INTERVAL_MIN_MS,
    },
    control::{
        cpu_allocation::CpuAllocationCoordinator,
        cpu_limiter::CpuLimiterController,
        dynamic_priority_boost::{DynamicPriorityBoostController, DynamicPriorityBoostState},
        gpu_priority::GpuPriorityController,
        io_priority::IoPriorityController,
        memory_priority::MemoryPriorityController,
        memory_trim::MemoryTrimController,
        power_plan::{ActivePlanCheckError, AdaptivePowerPlanRequest, PowerPlanController},
        priority_efficiency::PriorityEfficiencyController,
        process::ControlOwner,
        process_termination::{ProcessTerminationBatchResult, ProcessTerminationController},
        sleep_prevention::SleepPreventionController,
        suspension::SuspensionController,
        thread_priority::ThreadPriorityController,
        timer_resolution::TimerResolutionController,
    },
    cpu::{CpuUsageMonitor, PerProcessorUsageMonitor},
    cpu_topology::{LogicalProcessorInfo, LogicalProcessorKind},
    dashboard_metrics::IoUsageMonitor,
    features::cpu_control::cpu_allocation::{
        self, explicit_cpu_allocation_rules, processor_affinity_hard_settings,
        CpuAllocationSnapshot,
    },
    features::power_plan_control::by_running_app::{ByRunningAppManager, ByRunningAppSnapshot},
    features::power_plan_control::ByCpuLoadScheduler,
    features::watchdog::{
        instance_limits::{instance_limits_required, InstanceLimitsEvent, InstanceLimitsPolicy},
        keep_running::{
            CommitDisposition, KeepRunningManager, KeepRunningSnapshot, LaunchTicket, Observation,
            PauseReason,
        },
        sleep_prevention::SleepPreventionPolicy,
    },
    foreground::{
        cursor_is_shell_window, cursor_process, cursor_process_id, same_executable_path,
        shell_window_mouse_pressed, ProcessActionTarget, ProcessActionTargetError,
    },
    memory_trim_values::MemoryTrimSnapshot,
    metric_values::timer_resolution::TimerResolutionSnapshot,
    metric_values::{BottleneckSnapshot, CpuUsageSnapshot, IoUsageSnapshot},
    platform::windows::local_clock::ByTimeClock,
    power::{
        decision::{ManualPowerPlanError, PowerPlanStatus},
        AdaptivePowerDemand, AdaptivePowerProfile,
    },
    power_source,
    process_values::app_suspension::{AppSuspensionSnapshot, AppSuspensionStatus},
    process_values::cpu_limiter::CpuLimiterSnapshot,
    process_values::sleep_prevention::{
        SleepPreventionSnapshot, TemporarySleepPrevention, TemporarySleepPreventionDuration,
    },
    rules::{
        power_plan_inputs::{
            activity_power_plan_required, by_cpu_load_rules_required, by_cpu_load_sample_required,
            by_focus_required, by_running_app_required, by_time_rules_required,
            controller_activity_poll_required, has_idle_plan, ordinary_power_plan_waits_for_source,
            power_plan_checks_required,
        },
        set_execution_failure_suppression_threshold,
    },
    runtime::{
        observations::{
            activity::{activity_snapshot, ActivityState},
            CycleObservations,
        },
        scheduler::{RefreshDomain, RefreshSchedule, RefreshScheduler, SchedulerEvent},
    },
    self_power::{SelfPowerRequest, SelfPowerRetryWatcher},
    windows_events::{WindowsAutomationEvent, WindowsEventWatcher, WindowsEventWatcherMode},
};

pub(super) mod app_suspension;
use app_suspension::AppSuspensionManager;
mod timer_resolution;
use timer_resolution::TimerResolutionManager;
mod by_time;
mod dynamic_priority_boost;
mod gpu_priority;
mod instance_balancing;
mod instance_limits;
mod io_priority;
mod keep_running;
mod memory_priority;
mod memory_trim;
pub(crate) mod priority_compound;
use priority_compound::{
    efficiency_mode::{EfficiencyModeManager, EfficiencyModeSnapshot},
    process_priority::{ProcessPriorityManager, ProcessPrioritySnapshot},
};
pub(crate) mod adaptive_engine;
mod cpu_limiter;
mod placement_generation;
mod priority_dispatch;
mod priority_failures;
mod priority_plan;
mod priority_reconciliation;
mod refresh_plan;
mod requirements;
mod resource_thresholds;
use crate::process_values::ResourceThresholdsSnapshot;
use resource_thresholds::ResourceThresholdsManager;
mod runner;
mod sleep_prevention;
use sleep_prevention::SleepPreventionManager;
mod source_policy;
mod static_placement;
use cpu_limiter::CpuLimiterManager;
mod status;
pub(crate) mod thread_priority;
mod wake;
mod wake_schedule;

use adaptive_engine::{
    AdaptiveEngineProcessManager, AdaptiveEngineProcessSnapshot, AdaptiveEngineProcessUpdate,
};
use dynamic_priority_boost::{DynamicPriorityBoostManager, DynamicPriorityBoostSnapshot};
#[cfg(test)]
pub(crate) use gpu_priority::tests::{gpu_restriction_entries, gpu_skip_entries};
use gpu_priority::{GpuPriorityManager, GpuPrioritySnapshot};
pub(crate) use instance_balancing::{InstanceBalancingDetail, InstanceBalancingSnapshot};
use io_priority::{IoPriorityManager, IoPrioritySnapshot};
use memory_priority::{MemoryPriorityManager, MemoryPrioritySnapshot};
use memory_trim::MemoryTrimManager;
use placement_generation::record_cpu_allocation_reconciliation;
use priority_dispatch::PriorityDispatch;
use priority_plan::PriorityPlan;
use refresh_plan::{PassInputs, RefreshPlan, RunningAppRefresh};
use requirements::*;
use runner::*;
use source_policy::SourcePolicy;
use status::*;
use thread_priority::{ThreadPriorityManager, ThreadPrioritySnapshot};
use wake::*;
use wake_schedule::WakeSchedule;

const CPU_USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const PRIORITY_CONTROL_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const APP_SUSPENSION_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const APP_SUSPENSION_FOREGROUND_RELEASE_INTERVAL: Duration = Duration::from_millis(500);
const APP_SUSPENSION_SHELL_USER_INTENT_INTERVAL: Duration = Duration::from_millis(750);
const CPU_ALLOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const INSTANCE_BALANCING_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL: Duration = Duration::from_secs(1);
const CPU_ALLOCATION_RECONCILIATION_RETRY_MAX: Duration = Duration::from_secs(60);
const CPU_LIMITER_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const PERFORMANCE_MODE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const ADAPTIVE_POWER_PLAN_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const BOTTLENECK_CLASSIFIER_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const ADAPTIVE_IO_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const POWER_SOURCE_RECHECK_INTERVAL: Duration = Duration::from_secs(1);
const MEMORY_TRIM_REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MEMORY_TRIM_FOLLOW_UP_INTERVAL: Duration = Duration::from_secs(3);
const TIMER_RESOLUTION_REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const SLEEP_PREVENTION_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const TEMPORARY_SLEEP_WATCHER_RETIREMENT_INTERVAL: Duration = Duration::from_secs(1);
const KEEP_RUNNING_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const INSTANCE_LIMITS_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const PROCESS_APPEARANCE_SCAN_INTERVAL: Duration = Duration::from_secs(1);
const HIDDEN_AUTOMATION_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const ADAPTIVE_ENGINE_AUTOMATION_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const VISIBLE_AUTOMATION_REFRESH_INTERVAL: Duration = Duration::from_secs(3);
// Local UTC-offset transitions can change By Time applicability without a clock notification.
const SCHEDULE_RULE_MAX_SLEEP: Duration = Duration::from_secs(60);
const AUTO_EXCLUSION_PATCH_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const MAX_EXCLUSION_RETRY_INTERVAL: Duration = Duration::from_secs(300);

pub(crate) enum ExclusionSave {
    Applied,
    Retry,
    AwaitSettings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExclusionRetry {
    #[default]
    Ready,
    Scheduled {
        at: Instant,
        delay: Duration,
    },
    // The parked worker waits for the result without a timer or another policy pass.
    Delivering(Duration),
    AwaitSettings,
}

impl ExclusionRetry {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Scheduled { at, .. } => Some(at),
            _ => None,
        }
    }

    fn keeps_worker(self) -> bool {
        matches!(self, Self::Scheduled { .. } | Self::Delivering(_))
    }

    fn deliver(&mut self) {
        if let Self::Scheduled { delay, .. } = *self {
            *self = Self::Delivering(delay);
        }
    }

    fn schedule(&mut self) {
        let delay = match *self {
            Self::Delivering(previous) => (previous * 2).min(MAX_EXCLUSION_RETRY_INTERVAL),
            _ => AUTO_EXCLUSION_PATCH_RETRY_INTERVAL,
        };
        *self = Self::Scheduled {
            at: Instant::now() + delay,
            delay,
        };
    }
}

const PROCESS_CONTROL_COMMAND_QUEUE_CAPACITY: usize = 32;

type Notify = fn(&str, &str, bool) -> Result<(), String>;
type VisibilityCallback = Arc<dyn Fn(bool) + Send + Sync>;

#[derive(Clone, Copy)]
pub(crate) struct TrayDelivery {
    pub(crate) notify: Notify,
    pub(crate) is_hidden: fn() -> bool,
    pub(crate) watch: fn(&VisibilityCallback) -> fn(&VisibilityCallback),
}

struct VisibilitySubscription {
    callback: VisibilityCallback,
    unregister: fn(&VisibilityCallback),
}

impl Drop for VisibilitySubscription {
    fn drop(&mut self) {
        (self.unregister)(&self.callback);
    }
}

#[cfg(test)]
impl TrayDelivery {
    const DETACHED: Self = Self {
        notify: |_, _, _| Err("No notification sink in this test".into()),
        is_hidden: || false,
        watch: |_| |_| {},
    };
}

pub(crate) struct RuntimeStartup<'a> {
    pub(crate) diagnostics: crate::runtime::RuntimeDiagnostics,
    pub(crate) tray: TrayDelivery,
    pub(crate) settings: &'a RuntimeSettingsSnapshot,
    pub(crate) report_active_plan_read_error: fn(&str),
    pub(crate) report_suspension_cleanup_error: crate::control::suspension::CleanupReporter,
}

#[cfg(test)]
impl<'a> From<&'a RuntimeSettingsSnapshot> for RuntimeStartup<'a> {
    fn from(settings: &'a RuntimeSettingsSnapshot) -> Self {
        Self {
            settings,
            tray: TrayDelivery::DETACHED,
            diagnostics: crate::runtime::RuntimeDiagnostics::SILENT,
            report_active_plan_read_error: |_| {},
            report_suspension_cleanup_error: |_, _| {},
        }
    }
}

pub struct RuntimeHandle {
    shared: Arc<SharedAutomationState>,
    lifecycle: Mutex<()>,
    shutdown_result: Mutex<Option<Result<(), String>>>,
    thread: Mutex<Option<JoinHandle<Result<(), String>>>>,
    event_watcher: Mutex<Option<WindowsEventWatcher>>,
    input_hook: Mutex<Option<InputHook>>,
    self_power: Mutex<Option<SelfPowerRetryWatcher>>,
    tray_visibility_watcher: Mutex<Option<VisibilitySubscription>>,
    is_hidden: fn() -> bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RuntimeCommandError {
    #[error("The automation runtime has stopped.")]
    RuntimeStopped,
    #[error("The automation worker exited before processing the request.")]
    WorkerExited,
    #[error("Too many control requests are already waiting. Try again shortly.")]
    QueueFull,
    #[error("The selected power plan is no longer available.")]
    PowerPlanUnavailable,
    #[error(transparent)]
    PowerPlan(#[from] ManualPowerPlanError),
    #[error("{0}")]
    InvalidRequest(String),
    #[error("{0}")]
    CommandFailed(String),
}

#[derive(Debug)]
pub(crate) struct ProcessControlBatchResult {
    pub(crate) results: Vec<Result<(), String>>,
}

pub(crate) type ProcessControlActionReceiver =
    Receiver<Result<ProcessControlBatchResult, RuntimeCommandError>>;
pub(crate) type ProcessTerminationActionReceiver =
    Receiver<Result<ProcessTerminationBatchResult, RuntimeCommandError>>;
pub(crate) type AppSuspensionPathActionReceiver =
    Receiver<Result<AppSuspensionSnapshot, RuntimeCommandError>>;

impl ProcessControlBatchResult {
    pub(crate) fn into_process_list_result(self) -> Result<(), String> {
        let total = self.results.len();
        if total == 0 {
            return Err(t!("process_list.no_action_targets").into_owned());
        }
        let mut failures = self.results.into_iter().filter_map(Result::err);
        let Some(error) = failures.next() else {
            return Ok(());
        };
        Err(t!(
            "process_list.actions_failed",
            failed = 1 + failures.count(),
            total = total,
            error = error
        )
        .into_owned())
    }
}

struct TemporarySleepPreventionCommand {
    kind: TemporarySleepPrevention,
    duration: Option<TemporarySleepPreventionDuration>,
    requested_at: Instant,
    result: SyncSender<Result<(), RuntimeCommandError>>,
}

#[derive(Clone, Copy)]
pub(crate) enum ProcessListSetting {
    ProcessPriority(ProcessPrioritySetting),
    EfficiencyMode(bool),
    DynamicPriorityBoost(DynamicPriorityBoostState),
    ThreadPriority(ProcessThreadPrioritySetting),
    IoPriority(ProcessIoPriority),
    GpuPriority(ProcessGpuPriority),
    MemoryPriority(ProcessMemoryPriority),
}

impl ProcessListSetting {
    pub(crate) fn dynamic_priority_boost(
        value: ProcessDynamicPriorityBoostSetting,
    ) -> Option<Self> {
        value
            .disabled_flag()
            .map(DynamicPriorityBoostState::from_disabled)
            .map(Self::DynamicPriorityBoost)
    }
}

#[cfg(test)]
#[test]
fn process_list_boost_preserves_explicit_states() {
    use ProcessDynamicPriorityBoostSetting as Setting;

    for (value, expected) in [
        (Setting::Enabled, DynamicPriorityBoostState::Enabled),
        (Setting::Disabled, DynamicPriorityBoostState::Disabled),
    ] {
        assert!(matches!(
            ProcessListSetting::dynamic_priority_boost(value),
            Some(ProcessListSetting::DynamicPriorityBoost(state)) if state == expected
        ));
    }
}

enum ProcessControlCommand {
    ProcessPriority {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessPrioritySetting,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    EfficiencyMode {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        enabled: bool,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    DynamicPriorityBoost {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        state: DynamicPriorityBoostState,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    ThreadPriority {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessThreadPrioritySetting,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    IoPriority {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessIoPriority,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    GpuPriority {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessGpuPriority,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    MemoryPriority {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessMemoryPriority,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    RestoreProcessListSetting {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        expected: ProcessListSetting,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    AppSuspension {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        suspend: bool,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    AppSuspensionPathAction {
        executable_path: String,
        freeze: bool,
        result: SyncSender<Result<AppSuspensionSnapshot, RuntimeCommandError>>,
    },
    MemoryTrim {
        result: SyncSender<Result<MemoryTrimSnapshot, RuntimeCommandError>>,
    },
    ProcessMemoryTrim {
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        result: SyncSender<Result<ProcessControlBatchResult, RuntimeCommandError>>,
    },
    TemporarySleepPrevention(TemporarySleepPreventionCommand),
    StopProcesses {
        targets: Vec<ProcessActionTarget>,
        result: SyncSender<Result<ProcessTerminationBatchResult, RuntimeCommandError>>,
    },
    StopTreeIntent {
        roots: Vec<ProcessActionTarget>,
    },
    KeepRunningResume {
        executable_path: String,
    },
    SwitchPowerPlan {
        guid: String,
        result: SyncSender<Result<(), RuntimeCommandError>>,
    },
}

impl ProcessControlCommand {
    fn reject(self, error: RuntimeCommandError) {
        match self {
            Self::ProcessPriority { result, .. }
            | Self::EfficiencyMode { result, .. }
            | Self::DynamicPriorityBoost { result, .. }
            | Self::ThreadPriority { result, .. }
            | Self::IoPriority { result, .. }
            | Self::GpuPriority { result, .. }
            | Self::MemoryPriority { result, .. }
            | Self::RestoreProcessListSetting { result, .. }
            | Self::ProcessMemoryTrim { result, .. }
            | Self::AppSuspension { result, .. } => {
                let _ = result.try_send(Err(error));
            }
            Self::MemoryTrim { result } => {
                let _ = result.try_send(Err(error));
            }
            Self::StopProcesses { result, .. } => {
                let _ = result.try_send(Err(error));
            }
            Self::AppSuspensionPathAction { result, .. } => {
                let _ = result.try_send(Err(error));
            }
            Self::StopTreeIntent { .. } | Self::KeepRunningResume { .. } => {}
            Self::SwitchPowerPlan { result, .. }
            | Self::TemporarySleepPrevention(TemporarySleepPreventionCommand { result, .. }) => {
                let _ = result.try_send(Err(error));
            }
        }
    }

    fn is_memory_trim(&self) -> bool {
        matches!(self, Self::MemoryTrim { .. })
    }

    fn is_app_suspension(&self) -> bool {
        matches!(
            self,
            Self::AppSuspension { .. } | Self::AppSuspensionPathAction { .. }
        )
    }

    fn is_process_stop(&self) -> bool {
        matches!(
            self,
            Self::StopProcesses { .. } | Self::StopTreeIntent { .. }
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeFeatureStatus {
    pub bottleneck_classifier: BottleneckSnapshot,
    pub efficiency_mode: EfficiencyModeSnapshot,
    pub app_suspension: AppSuspensionSnapshot,
    pub cpu_sets_soft: CpuAllocationSnapshot,
    pub processor_affinity_hard: CpuAllocationSnapshot,
    pub(crate) instance_balancing: InstanceBalancingSnapshot,
    pub cpu_limiter: CpuLimiterSnapshot,
    pub by_running_app: ByRunningAppSnapshot,
    pub adaptive_engine_process: AdaptiveEngineProcessSnapshot,
    pub process_priority: ProcessPrioritySnapshot,
    pub thread_priority: ThreadPrioritySnapshot,
    pub dynamic_priority_boost: DynamicPriorityBoostSnapshot,
    pub io_priority: IoPrioritySnapshot,
    pub gpu_priority: GpuPrioritySnapshot,
    pub memory_priority: MemoryPrioritySnapshot,
    pub memory_trim: MemoryTrimSnapshot,
    pub resource_thresholds: ResourceThresholdsSnapshot,
    pub timer_resolution: TimerResolutionSnapshot,
    pub sleep_prevention: SleepPreventionSnapshot,
    pub(crate) keep_running: KeepRunningSnapshot,
}

#[derive(Debug, Clone)]
pub(crate) struct PowerPlanRuleContext {
    pub(crate) settings: Arc<Settings>,
    pub(crate) source: PowerSourceProfile,
}

impl PartialEq for PowerPlanRuleContext {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source && Arc::ptr_eq(&self.settings, &other.settings)
    }
}

impl Eq for PowerPlanRuleContext {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeStatusSnapshot {
    pub generation: u64,
    pub worker_error: Option<String>,
    pub feature_status: Arc<RuntimeFeatureStatus>,
    pub(crate) instance_limits:
        Option<Arc<crate::process_values::instance_limits::InstanceLimitsStatus>>,
    pub(crate) power_plan_status: Arc<PowerPlanStatus>,
    pub(crate) power_plan_rule_context: Option<PowerPlanRuleContext>,
    pub action_log_entries: Arc<[ActionLogEntry]>,
    pub action_log_summaries: Arc<ActionLogSummaries>,
    pub appearance_change_generation: u64,
}

struct SharedAutomationState {
    diagnostics: crate::runtime::RuntimeDiagnostics,
    notify: Notify,
    report_active_plan_read_error: fn(&str),
    report_suspension_cleanup_error: crate::control::suspension::CleanupReporter,
    state: Mutex<AutomationWorkerState>,
    changed: Condvar,
    status_generation: AtomicU64,
    pending_auto_exclusions_generation: AtomicU64,
    auto_exclusion_wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    session_ending: AtomicBool,
}

impl SharedAutomationState {
    fn lock_state(&self) -> MutexGuard<'_, AutomationWorkerState> {
        self.state.lock().unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            self.stop_after_state_failure(&mut state);
            state
        })
    }

    fn close_intake(&self) {
        let mut state = self.lock_state();
        // A callback already copied by the tray can outlive its registration.
        state.tray_power = None;
        state.exclusion_retry = ExclusionRetry::Ready;
        if !state.stop_requested {
            state.stop_requested = true;
            for command in state.process_control_commands.drain(..) {
                command.reject(RuntimeCommandError::RuntimeStopped);
            }
            self.changed.notify_one();
        }
    }

    fn request_session_end(&self) {
        self.close_intake();
        self.session_ending.store(true, Ordering::Release);
    }

    fn stop_after_state_failure(&self, state: &mut AutomationWorkerState) {
        const ERROR: &str = "Automation stopped after a runtime state failure. Restart Winderust to resume automation.";
        state.stop_requested = true;
        for command in state.process_control_commands.drain(..) {
            command.reject(RuntimeCommandError::RuntimeStopped);
        }
        state.status.worker_error = Some(ERROR.to_owned());
        bump_status_generation(self, state);
        self.state.clear_poison();
        self.changed.notify_all();
        (self.diagnostics.error)("runtime.automation.state_failed", format_args!("{ERROR}"));
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct AutomationWorkerState {
    settings: Arc<Settings>,
    runtime_revision: SettingsRevision,
    persisted_revision: SettingsRevision,
    change_generation: u64,
    status: RuntimeStatusSnapshot,

    pending_auto_exclusions: AutoExclusionPatch,
    pending_auto_exclusions_revision: Option<SettingsRevision>,
    exclusion_retry: ExclusionRetry,
    process_control_commands: VecDeque<ProcessControlCommand>,
    idle_action_log: Option<ActionLog>,
    action_log_clear_requested: bool,
    pending_events: AutomationWakeEvents,
    pending_guarded_thresholds: BTreeSet<&'static str>,
    pending_keep_running_resets: keep_running::PendingResets,
    pending_instance_limits_resets: instance_limits::PendingResets,
    pending_instance_balancing_resets: instance_balancing::PendingResets,
    pending_sleep_prevention_settings: PendingSleepPreventionSettings,
    input_activity: InputActivityTracker,
    input_hook_source: Option<Arc<AtomicBool>>,
    windows_event_watcher_active: bool,
    tray_power: Option<SelfPowerRequest>,
    worker_accepting_work: bool,
    stop_requested: bool,
}

#[derive(Default)]
struct PendingSleepPreventionSettings {
    history: SleepPreventionSettingsHistory,
    disabled: Option<Arc<Settings>>,
}

enum SleepPreventionSettingsHistory {
    Complete(Vec<Arc<Settings>>),
    Overflowed,
    CoverageInterrupted,
}

impl Default for SleepPreventionSettingsHistory {
    fn default() -> Self {
        Self::Complete(Vec::new())
    }
}

impl PendingSleepPreventionSettings {
    fn record(&mut self, settings: &Arc<Settings>, next: &Settings) {
        const MAX_INTERMEDIATE_SETTINGS: usize = 4;
        if matches!(
            self.history,
            SleepPreventionSettingsHistory::CoverageInterrupted
        ) {
            return;
        }
        // A saved configuration can filter callbacks before the watcher is synced,
        // even when it does not change Sleep Prevention's rule policy.
        if !Self::covers_sleep_events(settings) {
            self.history = SleepPreventionSettingsHistory::CoverageInterrupted;
            self.disabled = None;
            return;
        }
        if !settings.sleep_prevention.enabled && next.sleep_prevention.enabled {
            self.disabled.get_or_insert_with(|| Arc::clone(settings));
        }
        let SleepPreventionSettingsHistory::Complete(intermediate) = &mut self.history else {
            return;
        };
        if SleepPreventionPolicy::same_rearm_policy(settings, next) {
            return;
        }
        if intermediate.len() == MAX_INTERMEDIATE_SETTINGS {
            self.history = SleepPreventionSettingsHistory::Overflowed;
        } else {
            intermediate.push(Arc::clone(settings));
        }
    }

    fn covers_sleep_events(settings: &Settings) -> bool {
        windows_event_watcher_required(settings)
            && windows_event_wake_required(settings, WindowsAutomationEvent::SuspendResume)
            && windows_event_wake_required(settings, WindowsAutomationEvent::SessionChanged)
    }

    fn replay(&self) -> &[Arc<Settings>] {
        match &self.history {
            SleepPreventionSettingsHistory::Complete(intermediate) => intermediate,
            // A complete disable changed coverage for every enabled rule,
            // independent of any overlap between selectors.
            SleepPreventionSettingsHistory::Overflowed => self.disabled.as_slice(),
            SleepPreventionSettingsHistory::CoverageInterrupted => &[],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsEventWatcherChange {
    Started,
    Lost,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AutomationWakeEvents {
    settings_changed: bool,
    resource_thresholds_policy_changed: bool,
    resource_thresholds_watcher_gap: bool,
    restore_previous_plan_disabled: bool,
    tray_visibility_changed: bool,
    windows_event_watcher_change: Option<WindowsEventWatcherChange>,
    foreground_changed: bool,
    instance_preview_focus_changed: bool,
    window_created: bool,
    power_changed: bool,
    suspend_resume: bool,
    session_changed: bool,
    temporary_sleep_prevention_interrupted_at: Option<Instant>,
    clock_changed: bool,
    input_activity: bool,
    app_switch: bool,
    app_switch_mouse_click: bool,
}

impl AutomationWakeEvents {
    fn resource_thresholds_observations_interrupted(self) -> bool {
        self.suspend_resume
            || self.session_changed
            || self.resource_thresholds_watcher_gap
            || self.windows_event_watcher_change == Some(WindowsEventWatcherChange::Lost)
    }

    fn record_resource_thresholds_policy_change(&mut self, previous: &Settings, next: &Settings) {
        self.resource_thresholds_policy_changed |= previous.general.enabled != next.general.enabled
            || previous.general.allow_cross_session_process_control
                != next.general.allow_cross_session_process_control
            || !previous
                .resource_thresholds
                .same_monitoring_policy(&next.resource_thresholds);
    }

    fn insert_windows_event(&mut self, event: WindowsAutomationEvent) {
        match event {
            WindowsAutomationEvent::ForegroundChanged => self.foreground_changed = true,
            WindowsAutomationEvent::WindowCreated => self.window_created = true,
            WindowsAutomationEvent::PowerChanged => self.power_changed = true,
            WindowsAutomationEvent::SuspendResume => {
                self.power_changed = true;
                self.suspend_resume = true;
                self.temporary_sleep_prevention_interrupted_at = Some(Instant::now());
            }
            WindowsAutomationEvent::SessionChanged => {
                self.session_changed = true;
                self.temporary_sleep_prevention_interrupted_at = Some(Instant::now());
            }
            WindowsAutomationEvent::SessionNotificationsRestored => {
                self.resource_thresholds_watcher_gap = true;
            }
            WindowsAutomationEvent::ClockChanged => self.clock_changed = true,
            WindowsAutomationEvent::AppearanceChanged => {}
        }
    }
}

impl RuntimeHandle {
    pub(crate) fn start<'a>(startup: impl Into<RuntimeStartup<'a>>) -> Self {
        let RuntimeStartup {
            tray,
            diagnostics,
            settings,
            report_active_plan_read_error,
            report_suspension_cleanup_error,
        } = startup.into();
        let shared = Arc::new(SharedAutomationState {
            diagnostics,
            notify: tray.notify,
            report_active_plan_read_error,
            report_suspension_cleanup_error,
            state: Mutex::new(AutomationWorkerState {
                settings: Arc::clone(&settings.value),
                runtime_revision: settings.runtime_revision,
                persisted_revision: settings.persisted_revision,
                change_generation: 0,
                status: RuntimeStatusSnapshot {
                    generation: 1,
                    feature_status: Arc::new(RuntimeFeatureStatus::default()),
                    ..Default::default()
                },

                pending_auto_exclusions: AutoExclusionPatch::default(),
                pending_auto_exclusions_revision: None,
                exclusion_retry: Default::default(),
                process_control_commands: VecDeque::new(),
                idle_action_log: Some(ActionLog::default()),
                action_log_clear_requested: false,
                pending_events: AutomationWakeEvents::default(),
                pending_guarded_thresholds: Default::default(),
                pending_keep_running_resets: Default::default(),
                pending_instance_limits_resets: instance_limits::PendingResets::default(),
                pending_instance_balancing_resets: instance_balancing::PendingResets::default(),
                pending_sleep_prevention_settings: Default::default(),
                input_activity: InputActivityTracker::default(),
                input_hook_source: None,
                windows_event_watcher_active: false,
                tray_power: None,
                worker_accepting_work: false,
                stop_requested: false,
            }),
            changed: Condvar::new(),
            status_generation: AtomicU64::new(1),
            pending_auto_exclusions_generation: AtomicU64::new(0),
            auto_exclusion_wake: Mutex::new(None),
            session_ending: AtomicBool::new(false),
        });
        let self_power_shared = Arc::clone(&shared);
        let self_power_error = Mutex::new(None);
        let self_power = match SelfPowerRetryWatcher::start(
            preserve_self_priority_in_tray(&settings.value),
            Arc::new(move |result| {
                report_self_power_result(&self_power_shared, &self_power_error, result)
            }),
        ) {
            Ok(watcher) => {
                let request = watcher.request();
                request.set_hidden_mode((tray.is_hidden)());
                shared.lock_state().tray_power = Some(request);
                Some(watcher)
            }
            Err(error) => {
                update_worker_error(&shared, Some(error));
                None
            }
        };
        let visibility_shared = Arc::clone(&shared);
        let callback: VisibilityCallback = Arc::new(move |hidden| {
            notify_tray_visibility_changed(&visibility_shared, hidden);
        });
        let tray_visibility_watcher = VisibilitySubscription {
            unregister: (tray.watch)(&callback),
            callback,
        };
        let automation = Self {
            shared,
            lifecycle: Mutex::new(()),
            shutdown_result: Mutex::new(None),
            thread: Mutex::new(None),
            event_watcher: Mutex::new(None),
            input_hook: Mutex::new(None),
            self_power: Mutex::new(self_power),
            tray_visibility_watcher: Mutex::new(Some(tray_visibility_watcher)),
            is_hidden: tray.is_hidden,
        };
        automation.sync_windows_event_watcher(settings);
        automation.sync_input_hook(settings);
        let _ = automation.sync_worker(None);
        automation
    }

    pub fn replace_settings(&self, settings: &RuntimeSettingsSnapshot) {
        let mut wake_exclusions = false;
        let settings_changed = {
            let mut state = self.shared.lock_state();
            if state.stop_requested {
                return;
            }
            if state.persisted_revision != settings.persisted_revision {
                state.persisted_revision = settings.persisted_revision;
                instance_limits::cancel_preview(&self.shared, &mut state);
                if state.pending_auto_exclusions_revision.is_some() {
                    state.pending_auto_exclusions_revision = Some(settings.persisted_revision);
                    state.pending_auto_exclusions.base_revision = settings.persisted_revision;
                    if state.exclusion_retry == ExclusionRetry::AwaitSettings {
                        state.exclusion_retry = ExclusionRetry::Ready;
                        self.shared
                            .pending_auto_exclusions_generation
                            .fetch_add(1, Ordering::Release);
                        wake_exclusions = true;
                    }
                }
            }
            if state.runtime_revision == settings.runtime_revision {
                false
            } else {
                let state = &mut *state;
                state
                    .pending_events
                    .record_resource_thresholds_policy_change(&state.settings, &settings.value);
                if state.settings.advanced.process_guard != settings.value.advanced.process_guard {
                    state.pending_guarded_thresholds.extend(
                        crate::config::BUILT_IN_PROCESS_EXCLUSIONS
                            .iter()
                            .copied()
                            .filter(|name| {
                                !state.settings.advanced.process_guard.excludes(name)
                                    && settings.value.advanced.process_guard.excludes(name)
                            }),
                    );
                }
                keep_running::record_settings_changes(state, &settings.value);
                instance_limits::record_settings_changes(state, &settings.value);
                let balancing_changed =
                    instance_balancing::record_settings_changes(state, &settings.value);
                if balancing_changed {
                    bump_status_generation(&self.shared, state);
                }
                // A later save can restore the option before the worker sees this cancellation.
                if state.settings.general.restore_previous_power_plan
                    && !settings.value.general.restore_previous_power_plan
                {
                    state.pending_events.restore_previous_plan_disabled = true;
                }
                if state.pending_events.settings_changed {
                    state
                        .pending_sleep_prevention_settings
                        .record(&state.settings, &settings.value);
                }
                state.settings = Arc::clone(&settings.value);
                instance_limits::invalidate_view(&self.shared, state);
                state.runtime_revision = settings.runtime_revision;
                state.pending_events.settings_changed = true;
                state.change_generation = state.change_generation.wrapping_add(1);
                self.shared.changed.notify_one();
                true
            }
        };

        if wake_exclusions {
            wake_auto_exclusions(&self.shared);
        }
        if settings_changed {
            if let Some(watcher) = lock_unpoisoned(&self.self_power).as_ref() {
                // Session end can close intake while a save waits for the owner slot.
                // Serialize the latest policy's mailbox update with close_intake.
                let state = self.shared.lock_state();
                if state.tray_power.is_some() {
                    let preserve = preserve_self_priority_in_tray(&state.settings);
                    watcher.request().set_preserve_priority_in_tray(preserve);
                }
            }
            self.sync_windows_event_watcher(settings);
            self.sync_input_hook(settings);
            let _ = self.sync_worker(None);
        }
    }

    pub(crate) fn request_session_end(&self) {
        self.shared.request_session_end();
    }

    pub(crate) fn session_ending(&self) -> bool {
        self.shared.session_ending.load(Ordering::Acquire)
    }

    /// Closes intake, stops event sources, joins the worker, and restores self-power.
    /// Subsequent calls return the cached result without repeating cleanup.
    ///
    /// # Errors
    ///
    /// Reports collected shutdown and restoration failures, including a worker panic.
    pub fn shutdown(&self) -> Result<(), String> {
        let mut result = lock_unpoisoned(&self.shutdown_result);
        if let Some(result) = result.as_ref() {
            return result.clone();
        }
        let (event_watcher, input_hook, tray_visibility_watcher, thread) = {
            let _lifecycle = lock_unpoisoned(&self.lifecycle);
            self.shared.close_intake();
            (
                lock_unpoisoned(&self.event_watcher).take(),
                lock_unpoisoned(&self.input_hook).take(),
                lock_unpoisoned(&self.tray_visibility_watcher).take(),
                lock_unpoisoned(&self.thread).take(),
            )
        };
        // New admissions now see the stopped state while the existing owner drains.
        drop(tray_visibility_watcher);

        let mut errors = Vec::new();
        if let Some(mut watcher) = event_watcher {
            if let Err(error) = watcher.stop() {
                errors.push(format!("Windows event watcher shutdown failed: {error}"));
            }
        }
        if let Some(mut hook) = input_hook {
            if let Err(error) = hook.stop() {
                errors.push(format!("Input hook shutdown failed: {error}"));
            }
        }
        if let Some(thread) = thread {
            match thread.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => errors.push(format!(
                    "Background automation worker shutdown failed: {error}"
                )),
                Err(panic) => {
                    let reason = panic
                        .downcast::<&str>()
                        .map(|error| error.to_string())
                        .or_else(|panic| panic.downcast::<String>().map(|error| *error))
                        .unwrap_or_else(|_| "unknown panic".to_owned());
                    errors.push(format!(
                        "Background automation worker panicked during shutdown: {reason}"
                    ));
                }
            }
        }
        let self_power = lock_unpoisoned(&self.self_power).take();
        if let Some(mut watcher) = self_power {
            if let Err(error) = watcher.shutdown() {
                errors.push(format!("Winderust self-power restoration failed: {error}"));
            }
        }
        let outcome = if errors.is_empty() {
            Ok(())
        } else {
            let error = errors.join(" ");
            update_worker_error(&self.shared, Some(error.clone()));
            Err(error)
        };
        *result = Some(outcome.clone());
        outcome
    }

    pub(crate) fn status_generation(&self) -> u64 {
        self.shared.status_generation.load(Ordering::Acquire)
    }

    pub fn status_snapshot_since(&self, observed_generation: u64) -> Option<RuntimeStatusSnapshot> {
        if self.status_generation() == observed_generation {
            return None;
        }

        let mut state = self.shared.lock_state();
        if state.status.generation == observed_generation {
            return None;
        }
        let mut snapshot = state.status.clone();
        if !state.stop_requested {
            snapshot.worker_error = state.status.worker_error.take();
        }
        Some(snapshot)
    }

    pub fn clear_action_log(&self) {
        let mut state = self.shared.lock_state();
        if state.stop_requested {
            return;
        }
        state.status.action_log_entries = Arc::default();
        state.status.action_log_summaries = Arc::new(ActionLogSummaries::new());
        bump_status_generation(&self.shared, &mut state);
        if let Some(log) = &mut state.idle_action_log {
            log.clear();
        } else {
            state.action_log_clear_requested = true;
        }
        state.change_generation = state.change_generation.wrapping_add(1);
        self.shared.changed.notify_one();
    }

    /// The callback runs after the pending patch is published and the runtime lock is released.
    pub(crate) fn set_auto_exclusion_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *lock_unpoisoned(&self.shared.auto_exclusion_wake) = Some(wake);
    }

    pub fn take_auto_exclusion_patch_since(
        &self,
        observed_generation: &mut u64,
    ) -> Option<AutoExclusionPatch> {
        if self
            .shared
            .pending_auto_exclusions_generation
            .load(Ordering::Acquire)
            == *observed_generation
        {
            return None;
        }

        let mut state = self.shared.lock_state();
        let generation = self
            .shared
            .pending_auto_exclusions_generation
            .load(Ordering::Acquire);
        if state.stop_requested || generation == *observed_generation {
            return None;
        }
        if state.exclusion_retry == ExclusionRetry::AwaitSettings {
            *observed_generation = generation;
            return None;
        }
        if state
            .exclusion_retry
            .deadline()
            .is_some_and(|retry_at| Instant::now() < retry_at)
        {
            return None;
        }

        *observed_generation = generation;
        state.pending_auto_exclusions_revision = None;
        state.exclusion_retry.deliver();
        Some(std::mem::take(&mut state.pending_auto_exclusions))
    }

    pub(crate) fn finish_auto_exclusion_patch(
        &self,
        patch: AutoExclusionPatch,
        result: ExclusionSave,
    ) {
        let mut state = self.shared.lock_state();
        if state.stop_requested {
            return;
        }
        if matches!(result, ExclusionSave::Applied) {
            if state.exclusion_retry.keeps_worker() {
                state.exclusion_retry = ExclusionRetry::Ready;
                self.shared.changed.notify_one();
                let queued_during_save = state.pending_auto_exclusions_revision.is_some();
                drop(state);
                if queued_during_save {
                    wake_auto_exclusions(&self.shared);
                }
            }
            return;
        }

        merge_auto_exclusion_patch(&mut state.pending_auto_exclusions, patch);
        let persisted_revision = state.persisted_revision;
        state.pending_auto_exclusions.base_revision = persisted_revision;
        state.pending_auto_exclusions_revision = Some(persisted_revision);
        if matches!(result, ExclusionSave::AwaitSettings) {
            let release_waiter = state.exclusion_retry.keeps_worker();
            state.exclusion_retry = ExclusionRetry::AwaitSettings;
            if release_waiter {
                self.shared.changed.notify_one();
            }
            return;
        }
        state.exclusion_retry.schedule();
        self.shared
            .pending_auto_exclusions_generation
            .fetch_add(1, Ordering::Release);
        if state.worker_accepting_work {
            // Recompute the wait without invalidating any policy observations.
            self.shared.changed.notify_one();
        } else {
            drop(state);
            // The last automation may have retired before persistence failed.
            let _ = self.sync_worker(None);
        }
    }

    pub fn request_app_suspension_path_action(
        &self,
        executable_path: &str,
        freeze: bool,
    ) -> Result<AppSuspensionPathActionReceiver, RuntimeCommandError> {
        if !Path::new(executable_path).is_absolute() {
            return Err(RuntimeCommandError::InvalidRequest(
                "App Suspension requires an absolute executable path.".to_owned(),
            ));
        }
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::AppSuspensionPathAction {
            executable_path: executable_path.to_owned(),
            freeze,
            result,
        })?;
        Ok(receiver)
    }

    pub fn request_app_suspension_process_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        suspend: bool,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::AppSuspension {
            targets,
            suspend,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_dynamic_priority_boost_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        state: DynamicPriorityBoostState,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::DynamicPriorityBoost {
            targets,
            state,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_process_priority_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessPrioritySetting,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::ProcessPriority {
            targets,
            priority,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_efficiency_mode_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        enabled: bool,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::EfficiencyMode {
            targets,
            enabled,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_thread_priority_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessThreadPrioritySetting,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::ThreadPriority {
            targets,
            priority,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_io_priority_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessIoPriority,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::IoPriority {
            targets,
            priority,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_gpu_priority_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessGpuPriority,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::GpuPriority {
            targets,
            priority,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_memory_priority_action(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        priority: ProcessMemoryPriority,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::MemoryPriority {
            targets,
            priority,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_process_list_setting(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        setting: ProcessListSetting,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        match setting {
            ProcessListSetting::ProcessPriority(value) => {
                self.request_process_priority_action(targets, value)
            }
            ProcessListSetting::EfficiencyMode(value) => {
                self.request_efficiency_mode_action(targets, value)
            }
            ProcessListSetting::DynamicPriorityBoost(value) => {
                self.request_dynamic_priority_boost_action(targets, value)
            }
            ProcessListSetting::ThreadPriority(value) => {
                self.request_thread_priority_action(targets, value)
            }
            ProcessListSetting::IoPriority(value) => {
                self.request_io_priority_action(targets, value)
            }
            ProcessListSetting::GpuPriority(value) => {
                self.request_gpu_priority_action(targets, value)
            }
            ProcessListSetting::MemoryPriority(value) => {
                self.request_memory_priority_action(targets, value)
            }
        }
    }

    pub(crate) fn request_restore_process_list_setting(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
        expected: ProcessListSetting,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::RestoreProcessListSetting {
            targets,
            expected,
            result,
        })?;
        Ok(receiver)
    }

    fn enqueue_process_control_command(
        &self,
        command: ProcessControlCommand,
    ) -> Result<(), RuntimeCommandError> {
        self.sync_worker(Some(command))
    }

    pub(crate) fn request_power_plan_switch(
        &self,
        guid: String,
    ) -> Result<Receiver<Result<(), RuntimeCommandError>>, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::SwitchPowerPlan {
            guid,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_memory_trim_now(
        &self,
        result: SyncSender<Result<MemoryTrimSnapshot, RuntimeCommandError>>,
    ) -> Result<(), RuntimeCommandError> {
        self.enqueue_process_control_command(ProcessControlCommand::MemoryTrim { result })
    }

    pub(crate) fn request_process_memory_trim(
        &self,
        targets: Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
    ) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::ProcessMemoryTrim {
            targets,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_temporary_sleep_prevention(
        &self,
        kind: TemporarySleepPrevention,
        duration: Option<TemporarySleepPreventionDuration>,
        result: SyncSender<Result<(), RuntimeCommandError>>,
    ) -> Result<(), RuntimeCommandError> {
        self.enqueue_process_control_command(ProcessControlCommand::TemporarySleepPrevention(
            TemporarySleepPreventionCommand {
                kind,
                duration,
                requested_at: Instant::now(),
                result,
            },
        ))
    }

    pub(crate) fn request_process_termination(
        &self,
        targets: Vec<ProcessActionTarget>,
    ) -> Result<ProcessTerminationActionReceiver, RuntimeCommandError> {
        let (result, receiver) = sync_channel(1);
        self.enqueue_process_control_command(ProcessControlCommand::StopProcesses {
            targets,
            result,
        })?;
        Ok(receiver)
    }

    pub(crate) fn request_stop_tree_intent(
        &self,
        roots: &[ProcessActionTarget],
    ) -> Result<(), RuntimeCommandError> {
        self.enqueue_process_control_command(ProcessControlCommand::StopTreeIntent {
            roots: roots.to_vec(),
        })
    }

    pub(crate) fn request_keep_running_resume(
        &self,
        executable_path: String,
    ) -> Result<(), RuntimeCommandError> {
        self.enqueue_process_control_command(ProcessControlCommand::KeepRunningResume {
            executable_path,
        })
    }

    fn sync_worker(
        &self,
        command: Option<ProcessControlCommand>,
    ) -> Result<(), RuntimeCommandError> {
        let is_hidden = self.is_hidden;
        self.sync_worker_with_spawn(command, |shared| {
            thread::Builder::new()
                .name("winderust-automation".into())
                .spawn(move || {
                    run_background_automation(
                        shared,
                        power_source::is_plugged_in,
                        is_hidden,
                        RuntimeCore::run_bottleneck_classifier_update,
                    )
                })
        })
    }

    fn sync_worker_with_spawn(
        &self,
        command: Option<ProcessControlCommand>,
        spawn: impl FnOnce(Arc<SharedAutomationState>) -> io::Result<JoinHandle<Result<(), String>>>,
    ) -> Result<(), RuntimeCommandError> {
        // Admission and worker start share the shutdown lock so a failed start cannot
        // drain a command whose caller is still waiting to check the worker.
        let _lifecycle = lock_unpoisoned(&self.lifecycle);
        let mut thread = lock_unpoisoned(&self.thread);
        let start_requested = command.is_some();
        let worker_accepting_work = {
            let mut state = self.shared.lock_state();
            if state.stop_requested {
                return Err(RuntimeCommandError::RuntimeStopped);
            }
            if let Some(command) = command {
                if state.process_control_commands.len() >= PROCESS_CONTROL_COMMAND_QUEUE_CAPACITY {
                    return Err(RuntimeCommandError::QueueFull);
                }
                state.process_control_commands.push_back(command);
                state.change_generation = state.change_generation.wrapping_add(1);
                self.shared.changed.notify_one();
            }
            state.worker_accepting_work
        };

        if thread.as_ref().is_some_and(|thread| thread.is_finished())
            || (thread.is_some() && !worker_accepting_work)
        {
            if let Some(thread) = thread.take() {
                match thread.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => update_worker_error(
                        &self.shared,
                        Some(format!(
                            "Background automation worker exited unexpectedly: {error}"
                        )),
                    ),
                    Err(panic) => {
                        let reason = panic
                            .downcast::<&str>()
                            .map(|error| error.to_string())
                            .or_else(|panic| panic.downcast::<String>().map(|error| *error))
                            .unwrap_or_else(|_| "unknown panic".to_owned());
                        update_worker_error(
                            &self.shared,
                            Some(format!(
                                "Background automation worker panicked unexpectedly: {reason}"
                            )),
                        );
                    }
                }
            }
            self.shared.lock_state().worker_accepting_work = false;
        }

        if thread.is_some() {
            return Ok(());
        }
        {
            let mut state = self.shared.lock_state();
            if state.stop_requested {
                return Err(RuntimeCommandError::RuntimeStopped);
            }
            if !start_requested
                && !state.exclusion_retry.keeps_worker()
                && !automation_worker_required(&state.settings)
            {
                return Ok(());
            }
            state.worker_accepting_work = true;
        }
        match spawn(Arc::clone(&self.shared)) {
            Ok(started) => {
                *thread = Some(started);
                Ok(())
            }
            Err(error) => {
                let detail = format!("Could not start the background automation worker. {error}");
                let error = RuntimeCommandError::CommandFailed(detail.clone());
                {
                    let mut state = self.shared.lock_state();
                    state.worker_accepting_work = false;
                    for command in state.process_control_commands.drain(..) {
                        command.reject(error.clone());
                    }
                }
                update_worker_error(&self.shared, Some(detail));
                Err(error)
            }
        }
    }

    fn sync_windows_event_watcher(&self, settings: &RuntimeSettingsSnapshot) {
        let _lifecycle = lock_unpoisoned(&self.lifecycle);
        if self.shared.lock_state().stop_requested {
            return;
        }
        let mode = windows_event_watcher_mode(&settings.value);
        let mut watcher = lock_unpoisoned(&self.event_watcher);
        if let Some(retiring) = watcher
            .as_mut()
            .filter(|watcher| Some(watcher.mode()) != mode || !watcher.is_running())
        {
            // Stop suppresses event delivery before the watcher thread exits.
            notify_windows_event_watcher_lost(&self.shared, retiring.mode());
            if let Err(error) = retiring.stop() {
                update_worker_error(
                    &self.shared,
                    Some(format!("Could not stop the Windows event watcher: {error}")),
                );
                return;
            }
            *watcher = None;
        }

        if let Some(mode) = mode.filter(|_| watcher.is_none()) {
            let shared = Arc::clone(&self.shared);
            let stopped_shared = Arc::clone(&self.shared);
            match WindowsEventWatcher::start(
                mode,
                Arc::new(move |event| notify_windows_event(&shared, event)),
                Arc::new(move || notify_windows_event_watcher_lost(&stopped_shared, mode)),
                self.shared.diagnostics,
            ) {
                Ok(started) => *watcher = Some(started),
                Err(error) => {
                    *watcher = error.retiring;
                    update_worker_error(&self.shared, Some(error.detail));
                }
            }
        }

        // Event-driven safety gates and polling fallbacks require full watcher coverage.
        set_windows_event_watcher_active(
            &self.shared,
            watcher.as_ref().is_some_and(|watcher| {
                watcher.mode() == WindowsEventWatcherMode::Full && watcher.is_running()
            }),
        );
        // The watcher may stop between the liveness read and status publication.
        if watcher
            .as_ref()
            .is_some_and(|watcher| !watcher.is_running())
        {
            set_windows_event_watcher_active(&self.shared, false);
        }
    }

    fn sync_input_hook(&self, settings: &RuntimeSettingsSnapshot) {
        let _lifecycle = lock_unpoisoned(&self.lifecycle);
        if self.shared.lock_state().stop_requested {
            return;
        }
        let mut input_hook = lock_unpoisoned(&self.input_hook);
        let config = input_hook_config(&settings.value);
        if input_hook
            .as_ref()
            .is_some_and(|hook| hook.config() == config && hook.is_running())
            && self.shared.lock_state().input_hook_source.is_some()
        {
            return;
        }
        configure_input_activity(&self.shared, None);
        if let Some(retiring) = input_hook.as_mut() {
            if let Err(error) = retiring.stop() {
                update_worker_error(
                    &self.shared,
                    Some(format!("Could not stop the input hook: {error}")),
                );
                return;
            }
            *input_hook = None;
        }
        if config == InputHookConfig::default() {
            return;
        }

        let source = Arc::new(AtomicBool::new(false));
        let event_source = Arc::clone(&source);
        let stopped_source = Arc::clone(&source);
        let shared = Arc::clone(&self.shared);
        let stopped_shared = Arc::clone(&self.shared);
        match InputHook::install(
            config,
            Box::new(move |events| notify_input_event(&shared, &event_source, events)),
            move || input_hook_stopped(&stopped_shared, &stopped_source),
            self.shared.diagnostics,
        ) {
            Ok(installed) => {
                *input_hook = Some(installed);
                configure_input_activity(&self.shared, Some((source, config)));
            }
            Err(error) => {
                *input_hook = error.retiring;
                update_worker_error(&self.shared, Some(error.detail));
            }
        }
    }
}

fn preserve_self_priority_in_tray(settings: &Settings) -> bool {
    // A configured battery policy must be able to wake even when AC was idle under load.
    settings.general.enabled
        && (adaptive_engine_process_required(settings)
            || settings
                .on_battery
                .as_deref()
                .is_some_and(adaptive_engine_process_required))
}

fn report_self_power_result(
    shared: &SharedAutomationState,
    previous_error: &Mutex<Option<String>>,
    result: Result<(), String>,
) {
    let error = result.err();
    let mut previous = lock_unpoisoned(previous_error);
    if error != *previous {
        if let Some(error) = &error {
            (shared.diagnostics.error)("runtime.event_source.failed", format_args!("{error}"));
        }
    }
    let mut state = shared.lock_state();
    if (state.status.worker_error.is_none() || state.status.worker_error == *previous)
        && state.status.worker_error != error
    {
        state.status.worker_error = error.clone();
        bump_status_generation(shared, &mut state);
    }
    *previous = error;
}

impl Drop for RuntimeHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct AutomationWorkerExitGuard<'a> {
    shared: &'a SharedAutomationState,
}

impl Drop for AutomationWorkerExitGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.shared.lock_state();
        if std::thread::panicking() && !state.stop_requested {
            // A new worker cannot reconstruct the panicked worker's native ownership.
            self.shared.stop_after_state_failure(&mut state);
        }
        let exited_while_accepting_work = state.worker_accepting_work;
        state.worker_accepting_work = false;
        instance_limits::invalidate_view(self.shared, &mut state);
        let balancing_cleared = instance_balancing::clear_rule_status(&mut state);
        let temporary_cleared = state
            .status
            .feature_status
            .sleep_prevention
            .temporary
            .any_active();
        if temporary_cleared {
            let status = &mut Arc::make_mut(&mut state.status.feature_status).sleep_prevention;
            status.temporary = Default::default();
            status.system_requested = false;
            status.display_requested = false;
        }
        if balancing_cleared || temporary_cleared {
            bump_status_generation(self.shared, &mut state);
        }
        if exited_while_accepting_work {
            for command in state.process_control_commands.drain(..) {
                command.reject(RuntimeCommandError::WorkerExited);
            }
        }
        self.shared.changed.notify_all();
    }
}

fn run_background_automation(
    shared: Arc<SharedAutomationState>,
    power_source: impl Fn() -> Option<bool>,
    tray_hidden: impl Fn() -> bool,
    mut sample_bottleneck: impl FnMut(&mut RuntimeCore) -> BottleneckSnapshot,
) -> Result<(), String> {
    let _exit_guard = AutomationWorkerExitGuard { shared: &shared };
    // A retry-only wake needs no native resources, catalog or policy work.
    let retry_only = {
        let state = shared.lock_state();
        (state.exclusion_retry.keeps_worker()
            && state.process_control_commands.is_empty()
            && !automation_worker_required(&state.settings))
        .then_some(state.change_generation)
    };
    if retry_only.is_some_and(|generation| commit_worker_exit(&shared, generation)) {
        return Ok(());
    }
    let mut runner = RuntimeCore::for_worker(&shared)?;
    let mut scheduler = RefreshScheduler::new(Instant::now());
    let mut running_app_refresh = RunningAppRefresh::default();
    let mut priority_visibility = None;
    let mut fast_tuning_discovery = false;
    let mut cpu_allocation_reconciliation_retry_interval =
        CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL;

    while let Some(snapshot) = automation_snapshot(&shared) {
        if snapshot.action_log_clear_requested {
            runner.action_log.clear();
        }
        runner.action_log.begin_batch();
        let plugged_in = power_source();
        runner
            .resource_thresholds_manager
            .policy
            .withdraw_guarded(&snapshot.guarded_thresholds);
        runner.replay_sleep_prevention_settings(&snapshot);
        let configured_settings = snapshot.settings;
        let settings = active_power_source_settings(configured_settings.as_ref(), plugged_in);
        let change_generation = snapshot.change_generation;
        let cpu_allocation_release_retry_pending_at_pass_start =
            runner.cpu_allocation_release_retry_pending();
        let process_control_commands = snapshot.process_control_commands;
        let wake_events = snapshot.wake_events;
        let wake = WakeSchedule::new(&wake_events, &process_control_commands);
        runner
            .keep_running
            .invalidate_settings(&snapshot.keep_running_resets);
        if runner.keep_running.process_guard != configured_settings.advanced.process_guard {
            runner
                .keep_running
                .process_guard
                .clone_from(&configured_settings.advanced.process_guard);
        }
        runner.keep_running.sync_settings(
            &configured_settings.keep_running,
            configured_settings.general.enabled,
        );
        runner
            .instance_limits
            .apply_settings(&configured_settings, &snapshot.instance_limits_resets);
        let instance_balancing_reset = snapshot.instance_balancing_resets.all
            || !snapshot.instance_balancing_resets.targets.is_empty();
        runner.instance_balancing.sync(
            &configured_settings.instance_balancing,
            configured_settings.general.enabled,
            snapshot.instance_balancing_resets,
        );
        if wake.instance_context_changed {
            runner.instance_balancing.invalidate();
            runner.instance_limits.invalidate();
        }
        if snapshot.windows_event_watcher_active
            && wake_events.windows_event_watcher_change == Some(WindowsEventWatcherChange::Lost)
        {
            runner
                .keep_running
                .pause_all(PauseReason::UnsupportedContext);
        }
        if wake_events.suspend_resume {
            runner.keep_running.pause_all(PauseReason::Suspend);
        }
        if wake_events.session_changed {
            runner.keep_running.pause_all(PauseReason::SessionChanged);
        }
        runner.input_activity = snapshot.input_activity;
        let windows_event_watcher_active = snapshot.windows_event_watcher_active;
        let mut observations = CycleObservations::default();
        let hidden_to_tray = tray_hidden();
        let event_now = Instant::now();
        let temporary_sleep_ended = runner.sleep_prevention_manager.end_temporary_if_due(
            event_now,
            wake_events
                .temporary_sleep_prevention_interrupted_at
                .is_none()
                && runner
                    .temporary_sleep_watcher
                    .as_ref()
                    .is_some_and(WindowsEventWatcher::is_running),
        );
        let settings_changed = runner.note_settings(&configured_settings, wake_events, plugged_in);
        if settings_changed || wake_events.session_changed {
            running_app_refresh.context_changed();
        }
        let newly_blocked =
            !runner.recovery_blocked() && crate::crash_recovery::recovery_commands_blocked();
        if newly_blocked {
            runner.pause_priority_updates(event_now);
            update_worker_error(
                &shared,
                Some(t!("status.priority_recovery_blocked").into_owned()),
            );
        }
        wake.apply_events(
            &mut scheduler,
            event_now,
            &wake_events,
            settings_changed,
            instance_balancing_reset,
        );
        if wake_events.power_changed || wake_events.session_changed {
            if let Err(ActivePlanCheckError::Operation(error)) = runner.refresh_active_plan(true) {
                update_worker_error(&shared, Some(error));
            }
        }
        if wake_events.input_activity {
            scheduler.invalidate(SchedulerEvent::InputActivity, event_now);
        }
        let controller_poll_required = controller_activity_poll_required(settings);
        if controller_poll_required
            && scheduler.is_due(RefreshDomain::ControllerActivity, event_now)
        {
            if runner.poll_controller_activity(event_now) {
                scheduler.invalidate(SchedulerEvent::ControllerActivity, event_now);
            }
            scheduler.schedule_after(
                RefreshDomain::ControllerActivity,
                event_now,
                CONTROLLER_ACTIVITY_POLL_INTERVAL,
            );
        } else if !controller_poll_required {
            runner.clear_controller_activity();
            scheduler.schedule_now(RefreshDomain::ControllerActivity, event_now);
        }
        if (wake_events.app_switch || wake_events.app_switch_mouse_click)
            && app_suspension_focus_hooks_required(&configured_settings)
        {
            scheduler.invalidate(
                if wake_events.app_switch {
                    SchedulerEvent::AppSwitch
                } else {
                    SchedulerEvent::AppSwitchMouseClick
                },
                event_now,
            );
            if runner.app_suspension_active() {
                let app_suspension_status = if wake_events.app_switch {
                    runner.run_app_suspension_app_switch_release(&mut observations)
                } else {
                    runner.run_app_suspension_shell_click_release()
                };
                if let Some(app_suspension_status) = app_suspension_status {
                    update_app_suspension_status(
                        &shared,
                        app_suspension_release_status(app_suspension_status, &configured_settings),
                    );
                }
            }
        }
        let now = Instant::now();
        let mut plan = RefreshPlan::new(
            PassInputs {
                configured: &configured_settings,
                settings,
                plugged_in,
                watcher_active: windows_event_watcher_active,
                hidden: hidden_to_tray,
                settings_changed,
                newly_blocked,
                instance_balancing_reset,
                controller_poll_required,
                wake: &wake,
            },
            &runner,
            &mut fast_tuning_discovery,
        );
        if wake_events.foreground_changed && !settings_changed {
            plan.apply_foreground(&mut scheduler, now, settings, &runner);
        }
        let schedule = &plan.schedule;
        let source = &plan.source;
        let alternate_cpu_allocation_profile = source
            .cpu_allocation_wait
            .map(|_| configured_settings.battery_profile());
        wake.apply_commands(&mut scheduler, now);

        let mut focus_only = wake_events.foreground_changed
            && !settings_changed
            && !wake_events.power_changed
            && !wake_events.session_changed
            && !wake_events.suspend_resume
            && wake_events.windows_event_watcher_change.is_none()
            && !newly_blocked
            && process_control_commands.is_empty();
        if schedule.is_due(&scheduler, RefreshDomain::ProcessAppearance, now) {
            if runner.detect_process_appearance() {
                focus_only = false;
                scheduler.invalidate(SchedulerEvent::ProcessAppeared, now);
            }
            schedule.schedule_next(&mut scheduler, RefreshDomain::ProcessAppearance, now);
        } else if !schedule.required(RefreshDomain::ProcessAppearance) {
            runner.known_process_ids.clear();
            schedule.schedule_next(&mut scheduler, RefreshDomain::ProcessAppearance, now);
        }

        if schedule.is_due(
            &scheduler,
            RefreshDomain::AppSuspensionForegroundRelease,
            now,
        ) {
            if let Some(app_suspension_status) =
                runner.run_app_suspension_foreground_release(&mut observations)
            {
                update_app_suspension_status(
                    &shared,
                    app_suspension_release_status(app_suspension_status, &configured_settings),
                );
            }
            schedule.schedule_next(
                &mut scheduler,
                RefreshDomain::AppSuspensionForegroundRelease,
                now,
            );
        }

        // Leave the foreground suspension release ahead of window enumeration.
        if wake_events.foreground_changed || settings_changed {
            let previous = priority_visibility.take();
            if plan.priority.any_active()
                && (settings_changed || priority_foreground_domains(settings).next().is_some())
            {
                observations
                    .capture_priority_windows(plan.priority.needs_visible_windows(settings));
                if focus_only && observations.priority_observations_known() {
                    observations.begin_priority_visibility(previous);
                }
            }
        }
        let priority = PriorityDispatch {
            settings,
            shared: &shared,
            plan: &plan,
            now,
            focus_only,
        };
        priority.before_adaptive(&mut runner, &mut scheduler, &mut observations);
        let selection = runner.by_running_app_manager.selection();
        let winner = selection
            .winner()
            .filter(|_| plan.adaptive_uses_running_app);
        let lost = winner.and_then(|id| observations.process_generation_lost(id));
        let mut by_running_app_due = plan.running_app_due(&scheduler, now, lost);
        let adaptive_engine_process_status = if running_app_refresh.adaptive_due(
            &plan,
            &mut scheduler,
            now,
            by_running_app_due,
            selection,
        ) {
            let status = runner.run_adaptive_engine_process_update(
                settings,
                source.adaptive_engine_process_waits_for_source,
                alternate_cpu_allocation_profile,
                &mut observations,
            );
            if status.is_none() {
                // A new Game or lost winner needs reselection from this same
                // catalog. Keep Adaptive due until the refresh below completes.
                by_running_app_due = true;
            } else if !plan.adaptive_uses_running_app
                || !runner.by_running_app_manager.selection().is_unknown()
            {
                schedule.schedule_next(&mut scheduler, RefreshDomain::AdaptiveEngineProcess, now);
            }
            status
        } else {
            None
        };
        let cpu_behaviour = &settings.adaptive_engine_process;
        let scoped_placement = source.adaptive_engine_process_active
            && cpu_behaviour.background_processor_limit_enabled()
            && cpu_behaviour.limit_background_processors_during_restraint
            && !cpu_behaviour.placement_only_restraint_enabled();
        let restraints_before_commands = (scoped_placement
            && adaptive_engine_process_status.is_some()
            && process_control_commands.iter().any(|command| {
                matches!(
                    command,
                    ProcessControlCommand::ProcessPriority { .. }
                        | ProcessControlCommand::EfficiencyMode { .. }
                        | ProcessControlCommand::RestoreProcessListSetting {
                            expected: ProcessListSetting::ProcessPriority(_)
                                | ProcessListSetting::EfficiencyMode(_),
                            ..
                        }
                )
            }))
        .then(|| runner.verified_restraint_targets().collect::<Vec<_>>());
        if wake_events.tray_visibility_changed
            || (settings_changed && !schedule.required(RefreshDomain::BottleneckClassifier))
        {
            let status = runner.reset_bottleneck_classifier();
            if schedule.required(RefreshDomain::BottleneckClassifier) {
                scheduler.schedule_now(RefreshDomain::BottleneckClassifier, now);
            } else {
                update_bottleneck_classifier_status(&shared, status);
            }
        }
        if schedule.is_due(&scheduler, RefreshDomain::BottleneckClassifier, now) {
            #[cfg(test)]
            tests::CLASSIFIER_SAMPLES.fetch_add(1, Ordering::Relaxed);
            let status = sample_bottleneck(&mut runner);
            update_bottleneck_classifier_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::BottleneckClassifier, now);
        }
        priority.after_adaptive(&mut runner, &mut scheduler, &mut observations);
        let command_statuses = if process_control_commands.is_empty() {
            ProcessControlCommandStatuses::default()
        } else {
            runner.run_process_control_commands(
                &shared,
                process_control_commands,
                &mut observations,
            )
        };
        let manual_memory_trim_processed = command_statuses.memory_trim.is_some();
        if let Some(status) = command_statuses.memory_trim {
            update_memory_trim_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::MemoryTrim, now);
        }
        if let Some(status) = command_statuses.app_suspension {
            update_app_suspension_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::AppSuspension, now);
        }
        if schedule.is_due(&scheduler, RefreshDomain::AppSuspension, now) {
            let app_suspension_status =
                runner.run_app_suspension_update(&configured_settings, &[], &mut observations);
            update_app_suspension_status(&shared, app_suspension_status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::AppSuspension, now);
            if runner.app_suspension_active() {
                scheduler.schedule_now(RefreshDomain::AppSuspensionForegroundRelease, now);
            }
        }
        if schedule.is_due(&scheduler, RefreshDomain::CpuSetsSoft, now) {
            let status = if source
                .cpu_allocation_wait
                .is_some_and(|waiting| waiting.soft)
            {
                runner.pause_cpu_sets_soft_for_power_source()
            } else {
                runner.run_cpu_sets_soft_update(settings, &mut observations)
            };
            update_cpu_sets_soft_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::CpuSetsSoft, now);
        }
        if schedule.is_due(&scheduler, RefreshDomain::ProcessorAffinityHard, now) {
            let status = if source
                .cpu_allocation_wait
                .is_some_and(|waiting| waiting.hard)
            {
                runner.pause_processor_affinity_hard_for_power_source()
            } else {
                runner.run_processor_affinity_hard_update(settings, &mut observations)
            };
            update_processor_affinity_hard_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::ProcessorAffinityHard, now);
        }
        if schedule.is_due(&scheduler, RefreshDomain::InstanceBalancing, now) {
            let status = runner.run_instance_balancing_update(
                &shared,
                &configured_settings,
                settings,
                alternate_cpu_allocation_profile,
                windows_event_watcher_active,
            );
            instance_balancing::publish_status(
                &shared,
                &configured_settings,
                windows_event_watcher_active,
                status,
            );
            schedule.schedule_next(&mut scheduler, RefreshDomain::InstanceBalancing, now);
        }
        if schedule.is_due(&scheduler, RefreshDomain::CpuLimiter, now) {
            if plan.cpu_limiter_refresh_requested
                || (plan.cpu_limiter_release_pending && !runner.cpu_limiter_release_in_progress())
            {
                let cpu_limiter_status = CpuLimiterSnapshot {
                    source: plugged_in.map(|plugged_in| active_power_source(Some(plugged_in))),
                    waiting_for_power_source: source.cpu_limiter_waits_for_source,
                    ..runner.run_cpu_limiter_update(
                        settings,
                        source.cpu_limiter_waits_for_source,
                        &mut observations,
                    )
                };
                update_cpu_limiter_status(&shared, cpu_limiter_status);
            }
            schedule.schedule_next(&mut scheduler, RefreshDomain::CpuLimiter, now);
        }
        let reconciliation = CpuAllocationReconciliation::for_pass(
            runner.cpu_allocation_immediate_reconciliation_pending(),
            cpu_allocation_release_retry_pending_at_pass_start,
            &scheduler,
            now,
        );
        if let Some(reconciliation) = reconciliation {
            runner.run_cpu_allocation_reconciliation(
                &shared,
                settings,
                &mut observations,
                reconciliation,
            );
        }
        let cpu_allocation_release_retry_pending = runner.cpu_allocation_release_retry_pending();
        if reconciliation == Some(CpuAllocationReconciliation::IncludeReleaseRetries) {
            if cpu_allocation_release_retry_pending {
                scheduler.schedule_after(
                    RefreshDomain::CpuAllocationReconciliation,
                    now,
                    cpu_allocation_reconciliation_retry_interval,
                );
                cpu_allocation_reconciliation_retry_interval =
                    next_cpu_allocation_reconciliation_retry_interval(
                        cpu_allocation_reconciliation_retry_interval,
                    );
            } else {
                cpu_allocation_reconciliation_retry_interval =
                    CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL;
                scheduler.schedule_now(RefreshDomain::CpuAllocationReconciliation, now);
            }
        } else if !cpu_allocation_release_retry_pending_at_pass_start
            && cpu_allocation_release_retry_pending
        {
            cpu_allocation_reconciliation_retry_interval =
                next_cpu_allocation_reconciliation_retry_interval(
                    CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL,
                );
            scheduler.schedule_after(
                RefreshDomain::CpuAllocationReconciliation,
                now,
                CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL,
            );
        } else if !cpu_allocation_release_retry_pending {
            cpu_allocation_reconciliation_retry_interval =
                CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL;
            scheduler.schedule_now(RefreshDomain::CpuAllocationReconciliation, now);
        }
        // A late catalog can prove a generation was lost. Stop Tree intent cannot.
        let selection = runner.by_running_app_manager.selection();
        let session_failed = plan.adaptive_uses_running_app
            && !selection.is_unknown()
            && observations.session_read_failed();
        if session_failed {
            running_app_refresh.session_failed(
                adaptive_engine_process_status
                    .as_ref()
                    .is_some_and(|s| s.observation_paused),
            );
        }
        if by_running_app_due || session_failed {
            if let Some(by_running_app_status) =
                runner.run_by_running_app_update(settings, &mut observations)
            {
                update_by_running_app_status(&shared, by_running_app_status);
            }
            running_app_refresh.refreshed(
                &plan,
                &mut scheduler,
                now,
                runner.by_running_app_manager.selection(),
            );
        } else if lost.is_none()
            && winner.and_then(|id| observations.process_generation_lost(id)) == Some(true)
        {
            scheduler.schedule_now(RefreshDomain::ByRunningApp, now);
            scheduler.schedule_now(RefreshDomain::AdaptiveEngineProcess, now);
        }
        run_scheduled_memory_trim(
            &shared,
            schedule,
            &mut scheduler,
            now,
            manual_memory_trim_processed,
            || runner.run_memory_trim_update(&configured_settings, &mut observations),
        );
        // CPU rules and Memory Trim can reuse the same window matches until this point.
        if plan.priority.needs_visible_windows(settings) {
            if let Some(visible) = observations.take_priority_visibility() {
                priority_visibility = Some(visible);
            }
        }
        if schedule.is_due(&scheduler, RefreshDomain::ResourceThresholds, now) {
            let restores_affinity = |profile: &Settings| {
                let policy = &profile.adaptive_engine_process;
                profile.adaptive_engine.enabled
                    && policy.cpu_allocation_method.is_hard_affinity()
                    && policy.restore_affinity_before_managed_restart
            };
            let restore_affinity_before_restart = restores_affinity(settings)
                && (plugged_in.is_some()
                    || configured_settings
                        .on_battery
                        .as_deref()
                        .is_none_or(restores_affinity));
            let status = runner.run_resource_thresholds_update(
                &shared,
                configured_settings.as_ref(),
                restore_affinity_before_restart,
                &mut observations,
            );
            update_feature_status(
                &shared,
                status,
                |status| &status.resource_thresholds,
                |status| &mut status.resource_thresholds,
            );
            schedule.schedule_next(&mut scheduler, RefreshDomain::ResourceThresholds, now);
        }
        if schedule.is_due(&scheduler, RefreshDomain::KeepRunning, now) {
            let status = runner.keep_running.update(
                &configured_settings.keep_running,
                configured_settings.general.enabled,
                windows_event_watcher_active,
                |_, manager, ticket, now, observation| {
                    reserve_keep_running_commit(
                        &shared,
                        &configured_settings,
                        windows_event_watcher_active,
                        manager,
                        ticket,
                        now,
                        observation,
                    )
                },
                &mut runner.action_log,
            );
            runner.keep_running.notify_retry_exhaustion(
                shared.notify,
                |rule| {
                    let state = shared.lock_state();
                    keep_running_notification_is_current(&state, rule, windows_event_watcher_active)
                },
                &mut runner.action_log,
            );
            update_keep_running_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::KeepRunning, Instant::now());
        }
        if schedule.is_due(&scheduler, RefreshDomain::InstanceLimits, now) {
            runner.run_instance_limits_update(
                &shared,
                &configured_settings,
                windows_event_watcher_active,
                snapshot
                    .instance_limits_preview
                    .as_ref()
                    .map(|preview| (preview, event_now, &mut observations)),
            );
            schedule.schedule_next(
                &mut scheduler,
                RefreshDomain::InstanceLimits,
                Instant::now(),
            );
        }
        if schedule.is_due(&scheduler, RefreshDomain::TimerResolution, now) {
            let timer_resolution_status = runner.run_timer_resolution_update(
                settings,
                source.timer_resolution_waits_for_source,
                &mut observations,
            );
            plan.schedule_timer_resolution(&mut scheduler, now, &timer_resolution_status);
            update_timer_resolution_status(&shared, timer_resolution_status);
        }

        if temporary_sleep_ended
            || runner
                .sleep_prevention_manager
                .end_temporary_if_due(now, true)
            || schedule.is_due(&scheduler, RefreshDomain::SleepPrevention, now)
        {
            let status = runner.run_sleep_prevention_update(
                configured_settings.as_ref(),
                &mut observations,
                windows_event_watcher_active,
            );
            update_sleep_prevention_status(&shared, status);
            schedule.schedule_next(&mut scheduler, RefreshDomain::SleepPrevention, now);
        }
        for command in command_statuses.temporary_sleep_prevention {
            let commit = match commit_temporary_sleep_prevention(
                &shared,
                &mut runner.sleep_prevention_manager,
                &command,
                wake_events.temporary_sleep_prevention_interrupted_at,
                || ensure_temporary_sleep_watcher(&mut runner.temporary_sleep_watcher, &shared),
            ) {
                Ok(commit) => commit,
                Err(error) => {
                    let _ = command.result.try_send(Err(error));
                    continue;
                }
            };
            let (status, result) = match commit {
                TemporarySleepPreventionCommit::Update => {
                    let status = runner.run_sleep_prevention_update(
                        &configured_settings,
                        &mut observations,
                        windows_event_watcher_active,
                    );
                    let result = if command.duration.is_some()
                        && status.temporary.until(command.kind).is_none()
                    {
                        Err(RuntimeCommandError::CommandFailed(
                            status.last_error.clone().unwrap_or_else(|| {
                                t!("sleep_prevention.temporary_failed").into_owned()
                            }),
                        ))
                    } else {
                        Ok(())
                    };
                    (status, result)
                }
                TemporarySleepPreventionCommit::ReleaseForShutdown => {
                    let status = runner.release_sleep_prevention();
                    let result = status.last_error.clone().map_or(Ok(()), |error| {
                        Err(RuntimeCommandError::CommandFailed(error))
                    });
                    (status, result)
                }
            };
            update_sleep_prevention_status(&shared, status);
            let _ = command.result.try_send(result);
        }
        if runner
            .sleep_prevention_manager
            .temporary_wait(now)
            .is_none()
        {
            if let Some(retiring) = runner
                .temporary_sleep_watcher
                .as_mut()
                .filter(|watcher| watcher.is_running() || watcher.has_finished())
            {
                match retiring.stop() {
                    Ok(()) => runner.temporary_sleep_watcher = None,
                    Err(error) => update_worker_error(
                        &shared,
                        Some(format!(
                            "Could not stop the temporary sleep watcher: {error}"
                        )),
                    ),
                }
            }
        }

        // Reuse the catalogue if a process policy has already requested it this pass.
        if schedule.is_due(&scheduler, RefreshDomain::AdaptivePowerPlan, now) {
            if plan.adaptive_waits_for_source {
                if let Err(ActivePlanCheckError::Operation(error)) =
                    runner.wait_for_adaptive_power_plan_source()
                {
                    update_worker_error(&shared, Some(error));
                }
            } else {
                let restraint_source = plugged_in
                    .filter(|_| {
                        !plan.adaptive_uses_running_app
                            || !runner.by_running_app_manager.selection().is_unknown()
                    })
                    .map(|plugged_in| active_power_source(Some(plugged_in)));
                runner.run_adaptive_power_plan_update(
                    settings,
                    restraint_source,
                    &mut observations,
                );
            }
            schedule.schedule_next(&mut scheduler, RefreshDomain::AdaptivePowerPlan, now);
        }
        if let Some(error) = runner.retry_control_releases(&shared, Instant::now()) {
            update_worker_error(&shared, Some(error));
        }
        let restraint_changed_between_passes = runner.publish_adaptive_engine_process_status(
            &shared,
            active_power_source(plugged_in),
            (!source.adaptive_engine_process_waits_for_source).then_some(settings),
            adaptive_engine_process_status,
        );
        if scoped_placement
            && (restraint_changed_between_passes
                || restraints_before_commands
                    .is_some_and(|before| !runner.verified_restraint_targets().eq(before)))
        {
            scheduler.schedule_now(RefreshDomain::AdaptiveEngineProcess, now);
        }
        let wait_now = Instant::now();
        let power_plan_wait = if plan.power_plan_checks_required {
            run_scheduled_power_plan_check(&mut scheduler, wait_now, || {
                let activity = runner.activity_snapshot(settings, wait_now);
                let wall_time = (by_time_rules_required(settings)
                    && !source.power_plan_waits_for_source)
                    .then(|| ByTimeClock::capture().ok())
                    .flatten();
                if let Err(ActivePlanCheckError::Operation(error)) = runner.run_check(
                    &configured_settings,
                    plugged_in,
                    wall_time.as_ref(),
                    activity.state,
                    &mut observations,
                ) {
                    update_worker_error(&shared, Some(error));
                }
                let delay = if source.power_plan_waits_for_source {
                    Some(configured_check_interval(settings))
                } else {
                    power_plan_check_delay(
                        settings,
                        windows_event_watcher_active,
                        activity.idle_for,
                        wall_time.as_ref(),
                        runner.paused_cpu_load_readback_delay(settings, plugged_in, wait_now),
                    )
                };
                runner
                    .temporary_power_plan_retry_delay()
                    .map_or(delay, |retry| Some(min_worker_wait(delay, retry)))
            })
        } else {
            runner.clear_ordinary_power_plan_decision();
            scheduler.schedule_now(RefreshDomain::PowerPlanCheck, wait_now);
            None
        };
        if let Some(status) = runner
            .instance_balancing
            .take_settled_release_status(&runner.cpu_allocation_coordinator)
        {
            instance_balancing::publish_status(
                &shared,
                &configured_settings,
                windows_event_watcher_active,
                status,
            );
        }
        runner.publish_action_log_if_changed(&shared);
        let (power_plan_status, rule_context) = runner.power_plan_status();
        update_power_plan_status(&shared, power_plan_status, rule_context);

        let wait_for = plan.next_wait(
            &scheduler,
            &runner,
            wait_now,
            power_plan_wait,
            cpu_allocation_reconciliation_retry_interval,
            runner.temporary_sleep_watcher.is_some(),
        );
        #[cfg(test)]
        tests::idle_profile::record_pass(scheduler.take_due_checks());
        if automation_worker_can_exit(
            wait_for,
            || automation_worker_required(configured_settings.as_ref()),
            || runner.has_managed_process_control_state(),
        ) {
            if !worker_exit_is_still_idle(&shared, change_generation) {
                continue;
            }
            let shutdown_result = runner.shutdown();
            let (power_plan_status, rule_context) = runner.power_plan_status();
            update_power_plan_status(&shared, power_plan_status, rule_context);
            drop(runner);
            if let Err(error) = &shutdown_result {
                shared.stop_after_state_failure(&mut shared.lock_state());
                (shared.diagnostics.error)(
                    "runtime.automation.cleanup_failed",
                    format_args!("{error}"),
                );
            }
            if commit_worker_exit(&shared, change_generation) {
                return shutdown_result;
            }
            runner = RuntimeCore::for_worker(&shared)?;
            scheduler = RefreshScheduler::new(Instant::now());
            running_app_refresh = RunningAppRefresh::default();
            cpu_allocation_reconciliation_retry_interval =
                CPU_ALLOCATION_RECONCILIATION_RETRY_INITIAL;
            continue;
        }

        let sleep_now = Instant::now();
        let wait_for = remaining_worker_wait(
            wait_for,
            sleep_now - wait_now,
            runner.control_release_retry_delay(sleep_now),
            plan.source_recheck_required(&configured_settings),
        );
        if wait_for_wake(&shared, wait_for, change_generation) {
            break;
        }
    }

    runner.shutdown()
}

fn current_resource_thresholds_settings(
    shared: &SharedAutomationState,
    expected: &Settings,
    notification_rule: Option<usize>,
    app: &str,
) -> Option<Arc<Settings>> {
    let state = shared.lock_state();
    let allowed = !state.stop_requested
        && !state.pending_events.resource_thresholds_policy_changed
        && !state
            .pending_events
            .resource_thresholds_observations_interrupted()
        && crate::features::watchdog::resource_thresholds::actions::settings_allow(
            &state.settings,
            expected,
            &state.pending_guarded_thresholds,
            notification_rule,
            app,
        );
    allowed.then(|| Arc::clone(&state.settings))
}

fn reserve_keep_running_commit(
    shared: &SharedAutomationState,
    expected_settings: &Settings,
    expected_watcher_active: bool,
    manager: &mut KeepRunningManager,
    ticket: &LaunchTicket,
    now: Instant,
    observation: Observation<'_>,
) -> CommitDisposition {
    let state = shared.lock_state();
    let current_intents_clear = keep_running_context_is_current(&state, expected_watcher_active)
        && state.settings.general.enabled == expected_settings.general.enabled
        && state.settings.keep_running == expected_settings.keep_running
        && state.settings.advanced.process_guard == expected_settings.advanced.process_guard
        && !state.pending_events.settings_changed
        && state.pending_keep_running_resets.is_empty();
    // This reservation orders accepted intents; native launch calls run after the guard is released.
    manager.try_reserve_commit(now, ticket, observation, current_intents_clear)
}

fn keep_running_notification_is_current(
    state: &AutomationWorkerState,
    rule: &crate::config::KeepRunningRule,
    expected_watcher_active: bool,
) -> bool {
    state.settings.general.windows_notifications
        && state.settings.general.keep_running_notifications
        && keep_running_context_is_current(state, expected_watcher_active)
        && !state
            .pending_keep_running_resets
            .affects(rule.launch_executable())
        && !state
            .settings
            .advanced
            .process_guard
            .excludes(rule.launch_executable())
        && state.settings.keep_running.rules.contains(rule)
        && !state
            .process_control_commands
            .iter()
            .any(|command| match command {
                ProcessControlCommand::KeepRunningResume { executable_path } => {
                    same_executable_path(
                        Path::new(executable_path),
                        Path::new(rule.launch_executable()),
                    )
                }
                _ => false,
            })
}

fn keep_running_context_is_current(
    state: &AutomationWorkerState,
    expected_watcher_active: bool,
) -> bool {
    expected_watcher_active
        && state.windows_event_watcher_active
        && state.pending_events.windows_event_watcher_change.is_none()
        && !state.stop_requested
        && state.settings.general.enabled
        && state.settings.keep_running.enabled
        && !state.pending_events.suspend_resume
        && !state.pending_events.session_changed
        && !state
            .process_control_commands
            .iter()
            .any(ProcessControlCommand::is_process_stop)
}

fn active_power_source(plugged_in: Option<bool>) -> PowerSourceProfile {
    if plugged_in == Some(false) {
        PowerSourceProfile::OnBattery
    } else {
        PowerSourceProfile::PluggedIn
    }
}

fn active_power_source_settings(settings: &Settings, plugged_in: Option<bool>) -> &Settings {
    match active_power_source(plugged_in) {
        PowerSourceProfile::OnBattery => settings.battery_profile(),
        PowerSourceProfile::PluggedIn => settings,
    }
}

fn ensure_temporary_sleep_watcher(
    watcher: &mut Option<WindowsEventWatcher>,
    shared: &Arc<SharedAutomationState>,
) -> Result<(), RuntimeCommandError> {
    if !watcher
        .as_ref()
        .is_some_and(WindowsEventWatcher::is_running)
    {
        let unavailable = || {
            RuntimeCommandError::CommandFailed(
                t!("sleep_prevention.watcher_unavailable").into_owned(),
            )
        };
        if let Some(retiring) = watcher.as_mut() {
            if !retiring.has_finished() {
                return Err(unavailable());
            }
            retiring.stop().map_err(|_| unavailable())?;
            *watcher = None;
        }
        let events = Arc::clone(shared);
        let stopped = Arc::clone(shared);
        let started = WindowsEventWatcher::start(
            WindowsEventWatcherMode::SuspendResumeAndSession,
            Arc::new(move |event| {
                if matches!(
                    event,
                    WindowsAutomationEvent::SuspendResume | WindowsAutomationEvent::SessionChanged
                ) {
                    notify_temporary_sleep_watcher(&events, true);
                }
            }),
            Arc::new(move || notify_temporary_sleep_watcher(&stopped, false)),
            shared.diagnostics,
        );
        match started {
            Ok(started) => *watcher = Some(started),
            Err(error) => {
                *watcher = error.retiring;
                update_worker_error(shared, Some(error.detail));
            }
        }
        if !watcher
            .as_ref()
            .is_some_and(WindowsEventWatcher::is_running)
        {
            return Err(unavailable());
        }
    }
    Ok(())
}

enum TemporarySleepPreventionCommit {
    Update,
    ReleaseForShutdown,
}

fn commit_temporary_sleep_prevention(
    shared: &SharedAutomationState,
    manager: &mut SleepPreventionManager,
    command: &TemporarySleepPreventionCommand,
    interrupted: Option<Instant>,
    ensure_watcher: impl FnOnce() -> Result<(), RuntimeCommandError>,
) -> Result<TemporarySleepPreventionCommit, RuntimeCommandError> {
    let starts = command.duration.is_some();
    if starts {
        ensure_watcher()?;
    }
    // Watcher startup can wait. Commit the timer only after rechecking intake, and
    // leave the native reconciliation outside this lock.
    let state = shared.lock_state();
    if state.stop_requested {
        return if starts {
            Err(RuntimeCommandError::RuntimeStopped)
        } else {
            Ok(TemporarySleepPreventionCommit::ReleaseForShutdown)
        };
    }
    let pending_interruption = state
        .pending_events
        .temporary_sleep_prevention_interrupted_at;
    if starts
        && [interrupted, pending_interruption]
            .into_iter()
            .flatten()
            .any(|event| event >= command.requested_at)
    {
        return Err(RuntimeCommandError::CommandFailed(
            t!("sleep_prevention.temporary_interrupted").into_owned(),
        ));
    }
    manager.set_temporary(command.kind, command.duration, Instant::now());
    Ok(TemporarySleepPreventionCommit::Update)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuAllocationReconciliation {
    Immediate,
    IncludeReleaseRetries,
}

impl CpuAllocationReconciliation {
    fn for_pass(
        immediate_pending: bool,
        release_retry_pending_at_start: bool,
        scheduler: &RefreshScheduler,
        now: Instant,
    ) -> Option<Self> {
        if release_retry_pending_at_start
            && scheduler.is_due(RefreshDomain::CpuAllocationReconciliation, now)
        {
            Some(Self::IncludeReleaseRetries)
        } else {
            immediate_pending.then_some(Self::Immediate)
        }
    }
}

fn next_cpu_allocation_reconciliation_retry_interval(current: Duration) -> Duration {
    current
        .saturating_mul(2)
        .min(CPU_ALLOCATION_RECONCILIATION_RETRY_MAX)
}

fn worker_exit_is_still_idle(shared: &SharedAutomationState, observed_generation: u64) -> bool {
    let state = shared.lock_state();
    state.stop_requested || state.change_generation == observed_generation
}

// Periodic waits were measured before publishing status. Retry and power
// source delays are measured at the sleep boundary and must not be aged twice.
fn remaining_worker_wait(
    wait: Option<Duration>,
    elapsed: Duration,
    release_retry: Option<Duration>,
    recheck_source: bool,
) -> Option<Duration> {
    let mut remaining = wait.map(|delay| delay.saturating_sub(elapsed));
    if let Some(retry) = release_retry {
        remaining = Some(min_worker_wait(remaining, retry));
    }
    if recheck_source {
        remaining = Some(min_worker_wait(remaining, POWER_SOURCE_RECHECK_INTERVAL));
    }
    remaining
}

fn automation_worker_can_exit(
    wait_for: Option<Duration>,
    automation_required: impl FnOnce() -> bool,
    has_managed_process_state: impl FnOnce() -> bool,
) -> bool {
    // The managed-state check takes the suspension lock. Both checks are
    // relevant only when no deadline already keeps this worker alive.
    wait_for.is_none() && !automation_required() && !has_managed_process_state()
}

fn run_scheduled_memory_trim(
    shared: &SharedAutomationState,
    schedule: &RefreshSchedule,
    scheduler: &mut RefreshScheduler,
    now: Instant,
    manual_processed: bool,
    update: impl FnOnce() -> MemoryTrimSnapshot,
) {
    if manual_processed || !schedule.is_due(scheduler, RefreshDomain::MemoryTrim, now) {
        return;
    }
    let status = update();
    let (scheduled_at, interval) = if status.has_deferred_candidates {
        (Instant::now(), MEMORY_TRIM_FOLLOW_UP_INTERVAL)
    } else {
        (now, schedule.interval(RefreshDomain::MemoryTrim))
    };
    update_memory_trim_status(shared, status);
    scheduler.schedule_after(RefreshDomain::MemoryTrim, scheduled_at, interval);
}

fn run_scheduled_power_plan_check(
    scheduler: &mut RefreshScheduler,
    now: Instant,
    check: impl FnOnce() -> Option<Duration>,
) -> Option<Duration> {
    if scheduler.is_due(RefreshDomain::PowerPlanCheck, now) {
        let delay = check()?;
        scheduler.schedule_after(RefreshDomain::PowerPlanCheck, now, delay);
    }
    Some(scheduler.remaining(RefreshDomain::PowerPlanCheck, now))
}

fn min_worker_wait(current: Option<Duration>, candidate: Duration) -> Duration {
    current.map_or(candidate, |current| current.min(candidate))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod self_power_tests;

#[cfg(test)]
mod keep_running_intake_tests {
    use super::*;
    use crate::{
        config::KeepRunningRule,
        control::process::ProcessTargetKey,
        features::watchdog::keep_running::{
            AcceptanceDisposition, CleanupAction, DesktopBindingKey, PrepareDisposition,
            PreparedDisposition,
        },
    };

    fn settings() -> Settings {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.keep_running.enabled = true;
        settings
            .keep_running
            .rules
            .push(KeepRunningRule::new(r"C:\Apps\worker.exe".into()));
        settings
    }

    fn shared(settings: &Settings) -> SharedAutomationState {
        SharedAutomationState {
            diagnostics: crate::runtime::RuntimeDiagnostics::SILENT,
            notify: TrayDelivery::DETACHED.notify,
            report_active_plan_read_error: |_| {},
            report_suspension_cleanup_error: |_, _| {},
            state: Mutex::new(AutomationWorkerState {
                settings: Arc::new(settings.clone()),
                runtime_revision: SettingsRevision::initial(),
                persisted_revision: SettingsRevision::initial(),
                change_generation: 0,
                status: RuntimeStatusSnapshot::default(),
                pending_auto_exclusions: AutoExclusionPatch::default(),
                pending_auto_exclusions_revision: None,
                exclusion_retry: Default::default(),
                process_control_commands: VecDeque::new(),
                idle_action_log: Some(ActionLog::default()),
                action_log_clear_requested: false,
                pending_events: AutomationWakeEvents::default(),
                pending_guarded_thresholds: Default::default(),
                pending_keep_running_resets: Default::default(),
                pending_instance_limits_resets: instance_limits::PendingResets::default(),
                pending_instance_balancing_resets: instance_balancing::PendingResets::default(),
                pending_sleep_prevention_settings: Default::default(),
                input_activity: InputActivityTracker::default(),
                input_hook_source: None,
                windows_event_watcher_active: true,
                tray_power: None,
                worker_accepting_work: true,
                stop_requested: false,
            }),
            changed: Condvar::new(),
            status_generation: AtomicU64::new(0),
            pending_auto_exclusions_generation: AtomicU64::new(0),
            auto_exclusion_wake: Mutex::new(None),
            session_ending: AtomicBool::new(false),
        }
    }

    #[test]
    fn session_end_rejects_queued_process_commands_before_signalling_ui() {
        let shared = shared(&settings());
        let (result, receiver) = sync_channel(1);
        shared.lock_state().process_control_commands.push_back(
            ProcessControlCommand::StopProcesses {
                targets: vec![],
                result,
            },
        );

        assert!(!shared.session_ending.load(Ordering::Acquire));
        shared.request_session_end();
        assert!(shared.session_ending.load(Ordering::Acquire));
        let state = shared.lock_state();
        assert!(state.stop_requested);
        assert!(state.process_control_commands.is_empty());
        assert!(matches!(
            receiver.try_recv(),
            Ok(Err(RuntimeCommandError::RuntimeStopped))
        ));
        drop(state);
        shared.request_session_end();
    }

    #[test]
    fn keep_running_alert_reservation_uses_the_saved_rule_and_pending_resume() {
        let mut settings = settings();
        settings.keep_running.rules[0].notify = true;
        let rule = &settings.keep_running.rules[0];
        let shared = shared(&settings);
        let mut state = shared.lock_state();
        for (master, feature, allowed) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let general = &mut Arc::make_mut(&mut state.settings).general;
            general.windows_notifications = master;
            general.keep_running_notifications = feature;
            assert_eq!(
                keep_running_notification_is_current(&state, rule, true),
                allowed
            );
        }

        state.pending_events.settings_changed = true;
        Arc::make_mut(&mut state.settings).memory_trim.enabled = true;
        assert!(keep_running_notification_is_current(&state, rule, true));

        state
            .process_control_commands
            .push_back(ProcessControlCommand::KeepRunningResume {
                executable_path: rule.launch_executable().to_owned(),
            });
        assert!(!keep_running_notification_is_current(&state, rule, true));
        state.process_control_commands.clear();

        Arc::make_mut(&mut state.settings).keep_running.rules[0].notify = false;
        assert!(!keep_running_notification_is_current(&state, rule, true));
    }

    fn ready(now: Instant, context: &DesktopBindingKey) -> (KeepRunningManager, LaunchTicket) {
        let key = ProcessTargetKey::new(10, 1, Path::new(r"C:\Apps\worker.exe"));
        let mut manager = KeepRunningManager::default();
        manager.enable();
        manager.observe(
            now,
            Observation::Complete {
                observed_at: now,
                context,
                members: std::slice::from_ref(&key),
            },
        );
        manager.exited(now, &key);
        let due = now + KEEP_RUNNING_REFRESH_INTERVAL;
        let PrepareDisposition::Prepare(ticket) = manager.try_prepare(
            due,
            Observation::Complete {
                observed_at: due,
                context,
                members: &[],
            },
        ) else {
            panic!("Expected one preparation ticket");
        };
        assert_eq!(manager.prepared(due, &ticket), PreparedDisposition::Ready);
        (manager, ticket)
    }

    #[test]
    fn pending_intents_and_changed_eligibility_block_the_shared_mutex_reservation() {
        let base = Instant::now();
        let now = base + KEEP_RUNNING_REFRESH_INTERVAL;
        let context = DesktopBindingKey::new("desktop-a".into());
        let settings = settings();
        let blockers: [fn(&mut AutomationWorkerState); 9] = [
            |state| state.stop_requested = true,
            |state| state.windows_event_watcher_active = false,
            |state| {
                state.pending_events.windows_event_watcher_change =
                    Some(WindowsEventWatcherChange::Lost)
            },
            |state| state.pending_events.settings_changed = true,
            |state| {
                let mut settings = (*state.settings).clone();
                settings.keep_running.enabled = false;
                keep_running::record_settings_changes(state, &settings);
            },
            |state| state.pending_events.suspend_resume = true,
            |state| state.pending_events.session_changed = true,
            |state| Arc::make_mut(&mut state.settings).general.enabled = false,
            |state| {
                Arc::make_mut(&mut state.settings)
                    .keep_running
                    .rules
                    .clear()
            },
        ];
        for block in blockers {
            let shared = shared(&settings);
            block(&mut shared.lock_state());
            let (mut manager, ticket) = ready(base, &context);
            assert_eq!(
                reserve_keep_running_commit(
                    &shared,
                    &settings,
                    true,
                    &mut manager,
                    &ticket,
                    now,
                    Observation::Complete {
                        observed_at: now,
                        context: &context,
                        members: &[],
                    },
                ),
                CommitDisposition::Deferred
            );
        }
    }

    #[test]
    fn stop_intake_orders_before_reservation_and_the_mutex_is_released_before_launch() {
        let base = Instant::now();
        let now = base + KEEP_RUNNING_REFRESH_INTERVAL;
        let context = DesktopBindingKey::new("desktop-a".into());
        let settings = settings();
        let shared = shared(&settings);
        let (mut manager, ticket) = ready(base, &context);
        let (result, _receiver) = sync_channel(1);
        let stops = [
            ProcessControlCommand::StopProcesses {
                targets: vec![],
                result,
            },
            ProcessControlCommand::StopTreeIntent { roots: vec![] },
        ];
        let observation = Observation::Complete {
            observed_at: now,
            context: &context,
            members: &[],
        };
        for stop in stops {
            shared.lock_state().process_control_commands.push_back(stop);
            assert_eq!(
                reserve_keep_running_commit(
                    &shared,
                    &settings,
                    true,
                    &mut manager,
                    &ticket,
                    now,
                    observation,
                ),
                CommitDisposition::Deferred
            );
            shared.lock_state().process_control_commands.clear();
        }
        assert_eq!(
            reserve_keep_running_commit(
                &shared,
                &settings,
                true,
                &mut manager,
                &ticket,
                now,
                observation,
            ),
            CommitDisposition::Reserved
        );
        // Native execution can reacquire intake; the reservation helper returned its guard.
        let mut intake = shared
            .state
            .try_lock()
            .expect("reservation released intake");
        let (result, _receiver) = sync_channel(1);
        intake
            .process_control_commands
            .push_back(ProcessControlCommand::StopProcesses {
                targets: vec![],
                result,
            });
        drop(intake);
        assert_eq!(
            manager.pause(PauseReason::IntentionalStop),
            CleanupAction::None
        );
        assert_eq!(
            manager.accepted(
                &ticket,
                ProcessTargetKey::new(20, 2, Path::new(r"C:\Apps\worker.exe")),
            ),
            AcceptanceDisposition::Accepted
        );
    }

    #[test]
    fn keep_running_owns_global_worker_and_session_events_without_power_rules() {
        let settings = settings();
        assert!(automation_worker_required(&settings));
        assert!(windows_event_watcher_required(&settings));
        for event in [
            WindowsAutomationEvent::SuspendResume,
            WindowsAutomationEvent::SessionChanged,
        ] {
            assert!(windows_event_wake_required(&settings, event));
        }
        assert!(!power_plan_checks_required(&settings));
        assert_eq!(input_hook_config(&settings), InputHookConfig::default());
        let now = Instant::now();
        let mut scheduler = RefreshScheduler::new(now);
        scheduler.schedule_after(
            RefreshDomain::KeepRunning,
            now,
            KEEP_RUNNING_REFRESH_INTERVAL,
        );
        let mut plan = RefreshSchedule::default();
        plan.set(
            RefreshDomain::KeepRunning,
            true,
            KEEP_RUNNING_REFRESH_INTERVAL,
        );
        assert_eq!(
            plan.minimum_wait(&scheduler, None, now),
            Some(Duration::from_secs(1))
        );
    }
}
