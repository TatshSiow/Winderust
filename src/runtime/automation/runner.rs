use super::*;
use crate::features::watchdog::memory_trim::MemoryTrimStatus;
use crate::features::watchdog::sleep_prevention::SleepPreventionEnvironment;
use crate::runtime::observations::{CycleObservations, ForegroundCpuHistory};
use crate::{
    action_log::{ActionLogFeature, ActionLogResult},
    adaptive_engine_process::{focus_and_launch_profile_eligible, focus_process_priority_eligible},
    config::{
        AdaptiveEngineSettings, AdaptiveRestraintIoPriority, ProcessGuardSettings,
        ProcessIoPriority,
    },
    control::{
        io_priority::{
            IoPriorityApplyOutcome, IoPriorityClaim, IoPriorityPreservation,
            IoPriorityReleaseSummary,
        },
        memory_priority::MemoryPriorityReleaseOwner,
        power_plan::{AdaptiveProcessorPowerError, PowerPlanOwner, RestraintCoreParking},
        priority_efficiency::{
            AdaptiveRestraintProcess, AdaptiveRestraintState, PriorityEfficiencyReleaseSummary,
            ProcessPropertyApplyOutcome,
        },
        process::{ProcessControlError, ProcessControlTarget},
    },
    features::cpu_control::cpu_limiter::{
        has_affinity_rules, has_duty_cycle_limits, AffinityLimiter, AffinityLimiterCycle,
        DutyLimiterCycle,
    },
    foreground::{list_process_ids, process_count_label, process_session_id, ProcessInfo},
    rules::decision_engine::{matching_by_focus_rules, ordinary_power_plan_stop},
};
use std::{
    collections::{btree_map::Entry, BTreeSet},
    path::PathBuf,
};

fn app_suspension_lock_failure(error: String) -> AppSuspensionSnapshot {
    AppSuspensionSnapshot {
        status_unknown: true,
        status: AppSuspensionStatus::Error(error.clone()),
        last_error: Some(error),
        ..Default::default()
    }
}

pub(super) fn app_suspension_release_status(
    mut status: AppSuspensionSnapshot,
    settings: &Settings,
) -> AppSuspensionSnapshot {
    status.status = if !settings.general.enabled {
        AppSuspensionStatus::AutomationDisabled
    } else if !settings.app_suspension.enabled {
        AppSuspensionStatus::Disabled
    } else {
        return status;
    };
    status.enabled = false;
    status
}

fn app_suspension_status_with_retry(
    mut status: AppSuspensionSnapshot,
    controller: &SuspensionController,
) -> AppSuspensionSnapshot {
    if status.last_error.is_some() {
        return status;
    }
    if let Some(error) = controller.app_suspension_retry_error() {
        status.failed_actions = status.failed_actions.max(1);
        status.last_error = Some(error.to_owned());
    }
    status
}

pub(super) fn adaptive_power_plan_required(settings: &Settings) -> bool {
    settings.adaptive_engine.adaptive_processor_power_enabled
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct AdaptiveProcessorDemand {
    pub(super) peak_cpu_percent: Option<f32>,
    pub(super) performance_peak_cpu_percent: Option<f32>,
    pub(super) efficiency_peak_cpu_percent: Option<f32>,
}

pub(super) fn adaptive_processor_demand(
    usage: &[f32],
    processors: &[LogicalProcessorInfo],
) -> AdaptiveProcessorDemand {
    fn update_peak(peak: &mut Option<f32>, usage: f32) {
        *peak = Some(peak.map_or(usage, |current| current.max(usage)));
    }

    let mut demand = AdaptiveProcessorDemand::default();
    let hybrid = processors
        .iter()
        .any(|processor| processor.kind == LogicalProcessorKind::Performance)
        && processors
            .iter()
            .any(|processor| processor.kind == LogicalProcessorKind::Efficiency);
    if usage.len() != processors.len() {
        demand.peak_cpu_percent = usage.iter().copied().reduce(f32::max);
        return demand;
    }

    for (usage, processor) in usage.iter().copied().zip(processors) {
        match (hybrid, processor.kind) {
            (true, LogicalProcessorKind::Performance) => {
                update_peak(&mut demand.performance_peak_cpu_percent, usage);
            }
            (true, LogicalProcessorKind::Efficiency) => {
                update_peak(&mut demand.efficiency_peak_cpu_percent, usage);
            }
            _ => update_peak(&mut demand.peak_cpu_percent, usage),
        }
    }
    demand
}

struct ObservedSettings {
    configured: Arc<Settings>,
    plugged_in: Option<bool>,
}

impl ObservedSettings {
    fn effective(&self) -> &Settings {
        active_power_source_settings(&self.configured, self.plugged_in)
    }
}

#[derive(Default)]
pub(super) struct RuntimeCore {
    adaptive_processor_power_error: Option<AdaptiveProcessorPowerError>,
    shutdown_started: bool,
    last_settings: Option<ObservedSettings>,
    power_plan_controller: PowerPlanController,
    power_plan_rule_context: Option<PowerPlanRuleContext>,
    cpu_usage: CpuUsageSnapshot,
    cpu_usage_sampled_at: Option<Instant>,
    cpu_monitor: CpuUsageMonitor,
    bottleneck_classifier: BottleneckClassifier,
    per_processor_cpu_monitor: PerProcessorUsageMonitor,
    io_monitor: IoUsageMonitor,
    adaptive_processor_topology: Vec<LogicalProcessorInfo>,
    adaptive_class1_core_parking_supported: Option<bool>,
    adaptive_io_usage: IoUsageSnapshot,
    next_adaptive_io_refresh: Option<Instant>,
    adaptive_foreground_identity: Option<(u32, u64)>,
    adaptive_foreground_cpu_history: ForegroundCpuHistory,
    controller_activity_detector: ControllerActivityDetector,
    controller_observed_since: Option<Instant>,
    pub(super) input_activity: InputActivityTracker,
    by_cpu_load_scheduler: ByCpuLoadScheduler,
    efficiency_mode_manager: EfficiencyModeManager,
    pub(super) app_suspension_manager: AppSuspensionManager,
    pub(super) app_suspension_controller: Arc<Mutex<SuspensionController>>,
    last_app_suspension_shell_user_intent: Option<Instant>,
    cpu_sets_soft_manager: CpuAllocationManager,
    processor_affinity_hard_manager: CpuAllocationManager,
    pub(super) cpu_allocation_coordinator: CpuAllocationCoordinator,
    pub(super) instance_balancing: instance_balancing::Runtime,
    cpu_limiter_controller: Option<CpuLimiterController>,
    cpu_limiter_manager: CpuLimiterManager,
    affinity_limiter: AffinityLimiter,
    pub(super) by_running_app_manager: ByRunningAppManager,
    pub(super) action_log: ActionLog,
    action_log_session: Option<Arc<SharedAutomationState>>,
    adaptive_engine_process_manager: AdaptiveEngineProcessManager,
    adaptive_restraint_processes: Option<Arc<[AdaptiveRestraintProcess]>>,
    process_priority_manager: ProcessPriorityManager,
    priority_efficiency_controller: PriorityEfficiencyController,
    thread_priority_manager: ThreadPriorityManager,
    thread_priority_controller: ThreadPriorityController,
    dynamic_priority_boost_manager: DynamicPriorityBoostManager,
    dynamic_priority_boost_controller: DynamicPriorityBoostController,
    io_priority_manager: IoPriorityManager,
    io_priority_controller: IoPriorityController,
    gpu_priority_manager: GpuPriorityManager,
    gpu_priority_controller: GpuPriorityController,
    memory_priority_manager: MemoryPriorityManager,
    memory_priority_controller: MemoryPriorityController,
    memory_trim_manager: MemoryTrimManager,
    memory_trim_controller: MemoryTrimController,
    pub(super) resource_thresholds_manager: ResourceThresholdsManager,
    resource_thresholds_restart_cooldowns: Vec<(PathBuf, Instant)>,
    resource_thresholds_trim_cooldowns: Vec<(PathBuf, Instant)>,
    process_termination_controller: ProcessTerminationController,
    timer_resolution_manager: TimerResolutionManager,
    timer_resolution_controller: TimerResolutionController,
    pub(super) sleep_prevention_manager: SleepPreventionManager,
    sleep_prevention_controller: SleepPreventionController,
    pub(super) keep_running: keep_running::KeepRunningCoordinator,
    pub(super) instance_limits: InstanceLimitsManager,
    pub(super) known_process_ids: Vec<u32>,
    process_ids_scratch: Vec<u32>,
    published_action_log_revision: u64,
}

#[derive(Default)]
pub(super) struct ProcessControlCommandStatuses {
    pub(super) memory_trim: Option<MemoryTrimSnapshot>,
    pub(super) app_suspension: Option<AppSuspensionSnapshot>,
    pub(super) temporary_sleep_prevention: Vec<TemporarySleepPreventionCommand>,
}

const RESOURCE_THRESHOLDS_RESTART_COOLDOWN: Duration = Duration::from_secs(60);
const RESOURCE_THRESHOLDS_TRIM_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceThresholdsRestartOutcome {
    Applied,
    Cancelled,
    AlreadyRestarted,
    CoolingDown,
    BlockedByAppSuspension,
}

#[derive(Default)]
struct ResourceThresholdsActionCycle {
    termination_handled: BTreeSet<(u32, u64)>,
    restarts: std::collections::BTreeMap<
        Vec<(u32, u64)>,
        Result<ResourceThresholdsRestartOutcome, String>,
    >,
}

impl ResourceThresholdsActionCycle {
    fn skipped_termination_reason(
        &self,
        targets: &[crate::foreground::ProcessActionTarget],
    ) -> Option<&'static str> {
        if targets.is_empty()
            || targets.iter().any(|target| {
                !self
                    .termination_handled
                    .contains(&(target.id, target.creation_time))
            })
        {
            return None;
        }
        let mut key: Vec<_> = targets
            .iter()
            .map(|target| (target.id, target.creation_time))
            .collect();
        key.sort_unstable();
        Some(match self.restarts.get(&key) {
            Some(Ok(ResourceThresholdsRestartOutcome::Applied)) => {
                "resource_thresholds.already_restarted"
            }
            _ => "resource_thresholds.termination_already_handled",
        })
    }

    fn restart_once(
        &mut self,
        targets: &[crate::foreground::ProcessActionTarget],
        cooldowns: &mut Vec<(PathBuf, Instant)>,
        now: Instant,
        blocked_by_app_suspension: impl FnOnce() -> Result<bool, String>,
        restart: impl FnOnce() -> crate::control::process_restart::RestartResult,
    ) -> Result<ResourceThresholdsRestartOutcome, String> {
        use crate::control::process_restart::RestartOutcome;

        let mut key: Vec<_> = targets
            .iter()
            .map(|target| (target.id, target.creation_time))
            .collect();
        key.sort_unstable();
        let entry = match self.restarts.entry(key) {
            Entry::Occupied(entry) => {
                return match entry.get() {
                    Ok(ResourceThresholdsRestartOutcome::Applied) => {
                        Ok(ResourceThresholdsRestartOutcome::AlreadyRestarted)
                    }
                    outcome => outcome.clone(),
                };
            }
            Entry::Vacant(entry) => entry,
        };
        let outcome = (|| {
            cooldowns.retain(|(_, deadline)| now < *deadline);
            let path = targets.first().map(|target| &target.executable_path);
            if path.is_some_and(|path| {
                cooldowns
                    .iter()
                    .any(|(active_path, _)| same_executable_path(active_path, path))
            }) {
                return Ok(ResourceThresholdsRestartOutcome::CoolingDown);
            }
            if blocked_by_app_suspension()? {
                return Ok(ResourceThresholdsRestartOutcome::BlockedByAppSuspension);
            }
            let outcome = restart();
            if let Some(path) = path.filter(|_| outcome.result != Ok(RestartOutcome::Cancelled)) {
                cooldowns.push((path.clone(), now + RESOURCE_THRESHOLDS_RESTART_COOLDOWN));
            }
            self.termination_handled.extend(outcome.termination_handled);
            outcome.result.map(|result| match result {
                RestartOutcome::Relaunched => ResourceThresholdsRestartOutcome::Applied,
                RestartOutcome::Cancelled => ResourceThresholdsRestartOutcome::Cancelled,
            })
        })();
        entry.insert(outcome).clone()
    }
}

impl RuntimeCore {
    pub(super) fn for_worker(shared: &Arc<SharedAutomationState>) -> Result<Self, String> {
        let action_log = shared
            .lock_state()
            .idle_action_log
            .take()
            .ok_or_else(|| "Action Log is already owned by an automation worker.".to_owned())?;
        let mut runner = Self::default();
        runner.published_action_log_revision = action_log.revision();
        runner.action_log = action_log;
        runner.action_log_session = Some(Arc::clone(shared));
        Ok(runner)
    }

    pub(super) fn run_resource_thresholds_update(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Settings,
        restore_affinity_before_restart: bool,
        observations: &mut CycleObservations,
    ) -> ResourceThresholdsSnapshot {
        use crate::config::ResourceThresholdsAction;
        use rust_i18n::t;
        let (mut snapshot, mut events) = self.resource_thresholds_manager.update(
            &settings.resource_thresholds,
            &settings.advanced.process_guard,
            settings.general.enabled,
            observations,
        );
        // Prepare replacements first and skip trimming a process already stopped in this pass.
        events.sort_by_key(|event| match event.response.action {
            ResourceThresholdsAction::Restart => 0,
            ResourceThresholdsAction::TrimMemory => 2,
            _ => 1,
        });
        let mut actions = ResourceThresholdsActionCycle::default();
        let mut notification_error = None;
        for event in events {
            let level = t!(if event.critical {
                "resource_thresholds.critical"
            } else {
                "resource_thresholds.warning"
            });
            let metric = t!(event.metric.label_key());
            let process_id = event.process_id;
            let value = format!("{:.1}", event.value);
            let detail = t!(
                "resource_thresholds.trigger_detail",
                level = level,
                app = &event.name,
                count = event.process_count,
                metric = metric,
                value = value,
                comparison = "≥",
                threshold = event.response.threshold
            )
            .into_owned();
            let Some(current) =
                current_resource_thresholds_settings(shared, settings, None, &event.name)
            else {
                continue;
            };
            let mut action_detail = t!("resource_thresholds.alert").into_owned();
            if event.response.action.mutates_process() {
                let restarting = event.response.action == ResourceThresholdsAction::Restart;
                let result = if event.response.action == ResourceThresholdsAction::TrimMemory {
                    self.trim_resource_thresholds_targets(
                        &current,
                        &event.targets,
                        &actions,
                        observations,
                    )
                } else if restarting {
                    actions
                        .restart_once(
                            &event.targets,
                            &mut self.resource_thresholds_restart_cooldowns,
                            Instant::now(),
                            || {
                                self.app_suspension_controller
                                    .lock()
                                    .map_err(|_| {
                                        "Shared suspension state is unavailable.".to_owned()
                                    })?
                                    .app_suspension_blocks_restart(
                                        &event.targets,
                                        settings.general.allow_cross_session_process_control,
                                        &current.advanced.process_guard,
                                    )
                            },
                            || {
                                crate::control::process_restart::restart_app(
                                    event.targets.clone(),
                                    settings.general.allow_cross_session_process_control,
                                    |parent| {
                                        if restore_affinity_before_restart
                                            && self.cpu_allocation_coordinator.restore_adaptive_affinity_before_restart(
                                                parent,
                                                settings.general.allow_cross_session_process_control,
                                            )?
                                        {
                                            self.action_log.record(
                                                ActionLogFeature::AdaptiveEngine,
                                                Some(parent.id),
                                                &parent.name,
                                                ActionLogResult::Restored,
                                                "Restored the original processor affinity before restarting the app.",
                                            );
                                        }
                                        Ok(())
                                    },
                                    || {
                                        // Commit only after native preflight. Later settings apply to
                                        // future incidents while this exact batch finishes.
                                        let Some(latest) = current_resource_thresholds_settings(shared, settings, None, &event.name) else {
                                            return false;
                                        };
                                        self.keep_running.pause_targets(&event.targets, PauseReason::ResourceThresholds, &latest.advanced.process_guard);
                                        true
                                    },
                                    &current.advanced.process_guard,
                                )
                            },
                        )
                        .map(|outcome| match outcome {
                            ResourceThresholdsRestartOutcome::Applied => (
                                ActionLogResult::Applied,
                                t!("resource_thresholds.restarted", count = event.targets.len()),
                            ),
                            ResourceThresholdsRestartOutcome::Cancelled => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_cancelled"),
                            ),
                            ResourceThresholdsRestartOutcome::AlreadyRestarted => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_already_restarted"),
                            ),
                            ResourceThresholdsRestartOutcome::CoolingDown => (
                                ActionLogResult::Skipped,
                                t!(
                                    "resource_thresholds.restart_cooldown",
                                    seconds = RESOURCE_THRESHOLDS_RESTART_COOLDOWN.as_secs()
                                ),
                            ),
                            ResourceThresholdsRestartOutcome::BlockedByAppSuspension => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_app_suspended"),
                            ),
                        })
                } else if let Some(reason) = actions.skipped_termination_reason(&event.targets) {
                    Ok((ActionLogResult::Skipped, t!(reason)))
                } else {
                    self.keep_running.pause_targets(
                        &event.targets,
                        PauseReason::ResourceThresholds,
                        &current.advanced.process_guard,
                    );
                    let targets = event
                        .targets
                        .iter()
                        .filter(|target| {
                            !actions
                                .termination_handled
                                .contains(&(target.id, target.creation_time))
                        })
                        .cloned()
                        .collect();
                    let batch = self.process_termination_controller.terminate_batch(
                        targets,
                        settings.general.allow_cross_session_process_control,
                        &current.advanced.process_guard,
                    );
                    for result in &batch.results {
                        if result.outcome == crate::control::process_termination::ProcessTerminationOutcome::Requested {
                            actions.termination_handled.insert((result.target.id, result.target.creation_time));
                        }
                    }
                    batch.into_termination_result().map(|count| {
                        (
                            ActionLogResult::Applied,
                            t!("resource_thresholds.termination_requested", count = count),
                        )
                    })
                };
                let outcome = match result {
                    Ok((outcome, message)) => {
                        action_detail = message.into_owned();
                        outcome
                    }
                    Err(error) => {
                        snapshot.last_error = Some(error.clone());
                        action_detail = t!(
                            match event.response.action {
                                ResourceThresholdsAction::TrimMemory =>
                                    "resource_thresholds.trim_failed",
                                ResourceThresholdsAction::Restart =>
                                    "resource_thresholds.restart_failed",
                                _ => "resource_thresholds.termination_failed",
                            },
                            error = error
                        )
                        .to_string();
                        ActionLogResult::Failed
                    }
                };
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    outcome,
                    format!("{detail}. {action_detail}"),
                );
            }
            if event.notify
                && current_resource_thresholds_settings(
                    shared,
                    settings,
                    Some(event.rule_index),
                    &event.name,
                )
                .is_some()
            {
                let result = tray::show_notification(
                    &format!("Winderust {} · {level}", t!("nav.resource_thresholds")),
                    &t!(
                        "resource_thresholds.notification_body",
                        action = action_detail,
                        detail = detail
                    ),
                    event.critical,
                );
                let (outcome, reason) = match result {
                    Ok(()) => (
                        ActionLogResult::Applied,
                        format!("{detail}. {}", t!("resource_thresholds.notification_sent")),
                    ),
                    Err(error) => {
                        let error = error.localized();
                        notification_error = Some(error.clone());
                        (ActionLogResult::Failed, format!("{detail}. {error}"))
                    }
                };
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    outcome,
                    reason,
                );
            } else if event.response.action == ResourceThresholdsAction::Alert {
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    ActionLogResult::Applied,
                    detail,
                );
            }
        }
        snapshot.last_error = snapshot.last_error.or(notification_error);
        snapshot
    }

    fn trim_resource_thresholds_targets(
        &mut self,
        settings: &Settings,
        targets: &[ProcessActionTarget],
        actions: &ResourceThresholdsActionCycle,
        observations: &mut CycleObservations,
    ) -> Result<(ActionLogResult, std::borrow::Cow<'static, str>), String> {
        let mut targets = targets.iter().filter(|target| {
            !actions
                .termination_handled
                .contains(&(target.id, target.creation_time))
        });
        let Some(first) = targets.next() else {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_no_targets"),
            ));
        };
        let path = &first.executable_path;
        let excluded = path
            .to_str()
            .is_some_and(|path| settings.memory_trim.exclusion_enabled_for(path));
        if excluded {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_excluded"),
            ));
        }
        let Some(foreground) = observations
            .foreground_process()
            .filter(|process| process.executable_path.is_absolute())
        else {
            return Ok((
                ActionLogResult::Skipped,
                t!("memory_trim.manual_foreground_unknown"),
            ));
        };
        if same_executable_path(path, &foreground.executable_path) {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_foreground"),
            ));
        }
        let now = Instant::now();
        let cooldowns = &mut self.resource_thresholds_trim_cooldowns;
        cooldowns.retain(|(_, deadline)| now < *deadline);
        if cooldowns
            .iter()
            .any(|(active_path, _)| same_executable_path(active_path, path))
        {
            return Ok((
                ActionLogResult::Skipped,
                t!(
                    "resource_thresholds.trim_cooldown",
                    seconds = RESOURCE_THRESHOLDS_TRIM_COOLDOWN.as_secs()
                ),
            ));
        }
        cooldowns.push((path.clone(), now + RESOURCE_THRESHOLDS_TRIM_COOLDOWN));
        let mut trimmed = 0;
        let mut failed = 0;
        let mut first_error = None;
        for target in std::iter::once(first).chain(targets) {
            match self.memory_trim_controller.trim(
                &ProcessControlTarget::from_action_target(target)
                    .with_process_guard(&settings.advanced.process_guard),
                settings.general.allow_cross_session_process_control,
                0,
            ) {
                Ok(_) => trimmed += 1,
                Err(error) => {
                    failed += 1;
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Some(error) = first_error {
            return Err(format!(
                "{} {error}",
                t!(
                    "memory_trim.manual_failed",
                    trimmed = trimmed,
                    failed = failed
                )
            ));
        }
        Ok((
            ActionLogResult::Applied,
            t!("resource_thresholds.trimmed", count = trimmed),
        ))
    }

    fn with_app_suspension<R>(
        &mut self,
        apply: impl FnOnce(&mut AppSuspensionManager, &mut SuspensionController, &mut ActionLog) -> R,
    ) -> Result<R, String> {
        let suspension = Arc::clone(&self.app_suspension_controller);
        let mut controller = suspension
            .lock()
            .map_err(|_| "Shared suspension state is unavailable.".to_owned())?;
        Ok(apply(
            &mut self.app_suspension_manager,
            &mut controller,
            &mut self.action_log,
        ))
    }

    pub(super) fn shutdown(&mut self) -> Result<(), String> {
        if self.shutdown_started {
            return Ok(());
        }
        self.shutdown_started = true;
        self.keep_running.shutdown();

        let mut errors = Vec::<String>::new();
        let mut settings = self
            .last_settings
            .as_ref()
            .map(ObservedSettings::effective)
            .cloned()
            .unwrap_or_default();
        settings.general.enabled = false;
        let mut observations = CycleObservations::default();

        // Restore in the reverse order used by the automation loop. Several features can touch
        // the same process state, so relying on field drop order can restore an intermediate
        // Winderust-managed value instead of the value that preceded Winderust.
        // Priority, allocation, timer, and limiter controllers retry state left by the disabled
        // feature update. Use the final shutdown result so a transient error does not report
        // failure after that retry restored everything.
        collect_restore_error(
            &mut errors,
            "Sleep Prevention",
            self.release_sleep_prevention().last_error,
        );
        self.run_timer_resolution_update(&settings, false, &mut observations);
        if let Err(error) = self.timer_resolution_controller.shutdown() {
            errors.push(format!("Timer Resolution restoration failed: {error}"));
        }
        let _ = self.run_by_running_app_update(&settings, &mut observations);
        self.run_cpu_limiter_update(&settings, false, &mut observations);
        if let Some(mut controller) = self.cpu_limiter_controller.take() {
            if let Err(error) = controller.shutdown() {
                errors.push(format!("CPU Limiter restoration failed: {error}"));
            }
        }
        self.run_processor_affinity_hard_update(&settings, &mut observations);
        self.run_cpu_sets_soft_update(&settings, &mut observations);
        collect_restore_error(
            &mut errors,
            "App Suspension",
            self.run_app_suspension_update(&settings, &[], &mut observations)
                .last_error,
        );
        let suspension = Arc::clone(&self.app_suspension_controller);
        match suspension.lock() {
            Ok(mut controller) => {
                if let Err(error) = self
                    .app_suspension_manager
                    .shutdown(&mut controller, &mut self.action_log)
                {
                    errors.push(format!("App Suspension restoration failed: {error}"));
                }
                if let Err(error) = controller.shutdown() {
                    errors.push(format!("Suspension restoration failed: {error}"));
                }
            }
            Err(_) => errors.push("Suspension restoration state is unavailable.".to_owned()),
        }
        self.run_memory_priority_update(&settings, false, &mut observations);
        if let Err(error) = self.memory_priority_controller.shutdown() {
            errors.push(format!("Memory Priority restoration failed: {error}"));
        }
        self.run_gpu_priority_update(&settings, false, &mut observations);
        if let Err(error) = self.gpu_priority_controller.shutdown() {
            errors.push(format!("GPU Priority restoration failed: {error}"));
        }
        self.run_dynamic_priority_boost_update(&settings, false, &mut observations);
        if let Err(error) = self.dynamic_priority_boost_controller.shutdown() {
            errors.push(format!(
                "Dynamic Priority Boost restoration failed: {error}"
            ));
        }
        self.run_thread_priority_update(&settings, false, &mut observations);
        if let Err(error) = self.thread_priority_controller.shutdown() {
            errors.push(format!("Thread Priority restoration failed: {error}"));
        }
        self.run_process_priority_update(&settings, false, &mut observations);
        self.run_io_priority_update(&settings, false, &mut observations);
        if let Err(error) = self.io_priority_controller.shutdown() {
            errors.push(format!("I/O Priority restoration failed: {error}"));
        }
        self.run_adaptive_engine_process_update(&settings, false, None, &mut observations);
        if let Err(error) = self.cpu_allocation_coordinator.shutdown() {
            errors.push(format!("CPU allocation restoration failed: {error}"));
        }
        self.run_efficiency_mode_update(&settings, false, &mut observations);
        if let Err(error) = self.priority_efficiency_controller.shutdown() {
            errors.push(format!(
                "Process Priority and Efficiency restoration failed: {error}"
            ));
        }
        if let Err(error) = self.power_plan_controller.shutdown(Instant::now()) {
            errors.push(error);
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    pub(super) fn replay_sleep_prevention_settings(&mut self, snapshot: &AutomationSnapshot) {
        let events = snapshot.wake_events;
        let Some(previous) = &self.last_settings else {
            return;
        };
        let intermediate = snapshot.sleep_prevention_settings.replay();
        if intermediate.is_empty()
            || !snapshot.windows_event_watcher_active
            || events.windows_event_watcher_change.is_some()
            || events.suspend_resume
            || events.session_changed
        {
            return;
        }

        if PendingSleepPreventionSettings::covers_sleep_events(&previous.configured)
            && PendingSleepPreventionSettings::covers_sleep_events(&snapshot.settings)
        {
            for settings in intermediate {
                self.sleep_prevention_manager.note_configuration(settings);
            }
        }
    }

    pub(super) fn note_settings(
        &mut self,
        configured: &Arc<Settings>,
        events: AutomationWakeEvents,
        plugged_in: Option<bool>,
    ) -> bool {
        let settings = active_power_source_settings(configured, plugged_in);
        if events.restore_previous_plan_disabled || !settings.general.restore_previous_power_plan {
            self.power_plan_controller.cancel_temporary_restoration();
        }
        if events.resource_thresholds_policy_changed {
            self.resource_thresholds_manager.reset_incidents();
        } else if events.resource_thresholds_observations_interrupted() {
            self.resource_thresholds_manager.interrupt_observations();
        }
        self.action_log.set_mode(settings.advanced.action_log_mode);
        set_execution_failure_suppression_threshold(
            settings.advanced.execution_failure_suppression_threshold(),
        );

        if self
            .power_plan_rule_context
            .as_ref()
            .is_some_and(|context| context.source != active_power_source(plugged_in))
        {
            self.power_plan_rule_context = None;
        }
        let source_changed = self
            .last_settings
            .as_ref()
            .is_some_and(|previous| previous.plugged_in != plugged_in);
        if events.suspend_resume {
            self.adaptive_engine_process_manager
                .reset_pressure_observations("Windows resumed from sleep");
        }
        if source_changed
            || events.suspend_resume
            || events.session_changed
            || events.windows_event_watcher_change.is_some()
        {
            self.reset_adaptive_power_demand();
        }
        if events.suspend_resume || events.session_changed {
            self.adaptive_foreground_identity = None;
        }
        // A watcher transition invalidates the coverage behind accepted requests.
        if events.suspend_resume
            || (events.windows_event_watcher_change.is_some()
                && self.sleep_prevention_manager.rule_system_requested())
        {
            self.sleep_prevention_manager.suppress_and_release(
                &mut self.sleep_prevention_controller,
                configured,
                &mut self.action_log,
            );
        }
        let previous_settings = self.last_settings.as_ref().map(ObservedSettings::effective);
        let changed = previous_settings
            .is_none_or(|previous| !std::ptr::eq(previous, settings) && previous != settings);
        if changed
            && previous_settings.is_some_and(|previous| {
                previous.advanced.process_guard != settings.advanced.process_guard
            })
        {
            self.release_guarded_process_list(&settings.advanced.process_guard);
        }
        let cpu_usage_resumed = changed
            && self.last_settings.as_ref().is_some_and(|previous| {
                !cpu_usage_required(&previous.configured, previous.plugged_in)
                    && cpu_usage_required(configured, plugged_in)
            });
        if source_changed || events.suspend_resume || cpu_usage_resumed {
            self.cpu_usage = CpuUsageSnapshot::default();
            self.cpu_usage_sampled_at = None;
            self.cpu_monitor = CpuUsageMonitor::default();
        }
        let explicitly_changed = events.settings_changed || events.suspend_resume || source_changed;
        if source_changed
            || self
                .last_settings
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(&previous.configured, configured))
        {
            self.last_settings = Some(ObservedSettings {
                configured: Arc::clone(configured),
                plugged_in,
            });
        }
        if changed {
            self.power_plan_controller.clear_failures();
        }
        if changed || explicitly_changed {
            self.by_cpu_load_scheduler.reset();
            self.adaptive_engine_process_manager
                .invalidate_allocation_selection();
            if adaptive_power_plan_waits_for_source(configured, plugged_in) {
                self.power_plan_controller.reset_adaptive_demand();
            }
        }
        changed || explicitly_changed
    }

    pub(super) fn detect_process_appearance(&mut self) -> bool {
        list_process_ids(&mut self.process_ids_scratch).is_ok_and(|()| {
            process_ids_have_new_entries(&mut self.known_process_ids, &mut self.process_ids_scratch)
        })
    }

    pub(super) fn poll_controller_activity(&mut self, now: Instant) -> bool {
        self.controller_observed_since.get_or_insert(now);
        self.controller_activity_detector.poll(now)
    }

    pub(super) fn clear_controller_activity(&mut self) {
        self.controller_activity_detector.clear();
        self.controller_observed_since = None;
    }

    pub(super) fn publish_action_log_if_changed(&mut self, shared: &SharedAutomationState) {
        let revision = self.action_log.revision();
        if self.published_action_log_revision == revision {
            return;
        }

        let entries = self.action_log.entries_snapshot();
        let summaries = self.action_log.summaries();
        update_action_log(shared, &mut shared.lock_state(), entries, summaries);
        self.published_action_log_revision = revision;
    }

    pub(super) fn activity_snapshot(
        &self,
        settings: &Settings,
        now: Instant,
    ) -> crate::activity::ActivitySnapshot {
        let idle_timeout = Duration::from_secs(settings.by_activity.idle_timeout_seconds);
        let controller_idle_for = self.controller_activity_detector.idle_for(now).or_else(|| {
            self.controller_observed_since
                .map(|start| now.saturating_duration_since(start))
        });
        let idle_for = self.input_activity.idle_for(
            &settings.by_activity.input_detection,
            controller_idle_for,
            now,
        );
        activity_snapshot(idle_for, idle_timeout)
    }

    pub(super) fn run_efficiency_mode_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> EfficiencyModeSnapshot {
        if waiting_for_power_source {
            return self.efficiency_mode_manager.pause_for_power_source(
                &mut self.priority_efficiency_controller,
                &mut self.action_log,
            );
        }
        let foreground_process_id = observations.foreground_process_id();
        self.efficiency_mode_manager.update(
            &mut self.priority_efficiency_controller,
            &settings.efficiency_mode,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            foreground_process_id,
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_app_suspension_update(
        &mut self,
        settings: &Settings,
        manual_freeze_processes: &[String],
        observations: &mut CycleObservations,
    ) -> AppSuspensionSnapshot {
        let foreground_process_id = observations.foreground_process_id();
        self.with_app_suspension(|manager, controller, action_log| {
            let status = manager.update(
                controller,
                &settings.app_suspension,
                &settings.advanced.process_guard,
                settings.general.enabled,
                settings.general.allow_cross_session_process_control,
                foreground_process_id,
                manual_freeze_processes,
                observations,
                action_log,
            );
            app_suspension_status_with_retry(status, controller)
        })
        .unwrap_or_else(app_suspension_lock_failure)
    }

    fn with_app_suspension_release(
        &mut self,
        release: impl FnOnce(
            &mut AppSuspensionManager,
            &mut SuspensionController,
            &mut ActionLog,
        ) -> Option<AppSuspensionSnapshot>,
    ) -> Option<AppSuspensionSnapshot> {
        self.with_app_suspension(|manager, controller, action_log| {
            release(manager, controller, action_log)
                .map(|status| app_suspension_status_with_retry(status, controller))
        })
        .unwrap_or_else(|error| Some(app_suspension_lock_failure(error)))
    }

    pub(super) fn run_app_suspension_foreground_release(
        &mut self,
        observations: &mut CycleObservations,
    ) -> Option<AppSuspensionSnapshot> {
        let now = Instant::now();
        if shell_window_mouse_pressed() && self.app_suspension_shell_user_intent_due(now) {
            self.last_app_suspension_shell_user_intent = Some(now);
            let status = self.with_app_suspension_release(|manager, controller, action_log| {
                manager.release_all_suspended_processes_for_user_intent(controller, action_log)
            });
            if let Some(status) = status {
                return Some(status);
            }
        }

        let foreground_process_id = observations.foreground_process_id();
        let foreground_process = observations.foreground_process();
        let status = foreground_process_id.and_then(|process_id| {
            self.with_app_suspension_release(|manager, controller, action_log| {
                manager.release_interactive_process(
                    controller,
                    process_id,
                    foreground_process
                        .as_ref()
                        .filter(|process| process.id == process_id)
                        .map(|process| process.executable_path.as_path()),
                    action_log,
                )
            })
        });
        if let Some(status) = status {
            return Some(status);
        }

        let cursor_process_id = cursor_process_id()?;
        if foreground_process_id == Some(cursor_process_id) {
            return None;
        }
        let cursor_process = cursor_process();
        self.with_app_suspension_release(|manager, controller, action_log| {
            manager.release_interactive_process(
                controller,
                cursor_process_id,
                cursor_process
                    .as_ref()
                    .filter(|process| process.id == cursor_process_id)
                    .map(|process| process.executable_path.as_path()),
                action_log,
            )
        })
    }

    pub(super) fn run_app_suspension_app_switch_release(
        &mut self,
        observations: &mut CycleObservations,
    ) -> Option<AppSuspensionSnapshot> {
        self.with_app_suspension_release(|manager, controller, action_log| {
            manager.release_window_owner_processes_for_user_intent(
                controller,
                observations.top_level_window_process_ids().as_ref(),
                action_log,
            )
        })
    }

    pub(super) fn run_app_suspension_shell_click_release(
        &mut self,
    ) -> Option<AppSuspensionSnapshot> {
        if !cursor_is_shell_window() {
            return None;
        }

        self.with_app_suspension_release(|manager, controller, action_log| {
            manager.release_all_suspended_processes_for_user_intent(controller, action_log)
        })
    }

    pub(super) fn app_suspension_shell_user_intent_due(&self, now: Instant) -> bool {
        self.last_app_suspension_shell_user_intent
            .is_none_or(|last| {
                now.duration_since(last) >= APP_SUSPENSION_SHELL_USER_INTENT_INTERVAL
            })
    }

    pub(super) fn pause_cpu_sets_soft_for_power_source(&mut self) -> CpuAllocationSnapshot {
        self.cpu_sets_soft_manager.pause_for_power_source(
            &mut self.cpu_allocation_coordinator,
            ControlOwner::CpuSetsSoft,
            &mut self.action_log,
        )
    }

    pub(super) fn pause_processor_affinity_hard_for_power_source(
        &mut self,
    ) -> CpuAllocationSnapshot {
        self.processor_affinity_hard_manager.pause_for_power_source(
            &mut self.cpu_allocation_coordinator,
            ControlOwner::ProcessorAffinityHard,
            &mut self.action_log,
        )
    }

    pub(super) fn run_cpu_sets_soft_update(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
    ) -> CpuAllocationSnapshot {
        self.cpu_sets_soft_manager.update(
            &mut self.cpu_allocation_coordinator,
            ControlOwner::CpuSetsSoft,
            &settings.cpu_sets_soft,
            &[],
            &settings.advanced.process_guard,
            (
                cpu_allocation::CpuAllocationMode::SoftCpuSets,
                ActionLogFeature::CpuSetsSoft,
            ),
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_processor_affinity_hard_update(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
    ) -> CpuAllocationSnapshot {
        let processor_affinity_hard = processor_affinity_hard_settings(settings);
        self.processor_affinity_hard_manager.update(
            &mut self.cpu_allocation_coordinator,
            ControlOwner::ProcessorAffinityHard,
            &processor_affinity_hard,
            &settings.cpu_sets_soft.rules,
            &settings.advanced.process_guard,
            (
                cpu_allocation::CpuAllocationMode::HardAffinity,
                ActionLogFeature::ProcessorAffinityHard,
            ),
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_cpu_limiter_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> CpuLimiterSnapshot {
        let mut snapshot =
            self.run_cpu_limiter_duty_cycle(settings, waiting_for_power_source, observations);
        let enabled =
            settings.general.enabled && settings.cpu_limiter.enabled && !waiting_for_power_source;
        let duty_targets = if enabled && has_affinity_rules(&settings.cpu_limiter) {
            self.cpu_limiter_controller
                .as_ref()
                .map(CpuLimiterController::managed_target_keys)
                .transpose()
        } else {
            Ok(None)
        };
        let empty = BTreeSet::new();
        self.affinity_limiter.update(
            AffinityLimiterCycle {
                process_guard: &settings.advanced.process_guard,
                settings: &settings.cpu_limiter,
                enabled,
                allow_cross_session_process_control: settings
                    .general
                    .allow_cross_session_process_control,
                duty_targets: duty_targets
                    .as_ref()
                    .map(|targets| targets.as_ref().unwrap_or(&empty))
                    .map_err(String::as_str),
                duty_controller: self.cpu_limiter_controller.as_ref(),
                observations,
            },
            &mut self.cpu_allocation_coordinator,
            &mut self.action_log,
            &mut snapshot,
        );
        snapshot
    }

    fn run_cpu_limiter_duty_cycle(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> CpuLimiterSnapshot {
        if waiting_for_power_source {
            return match self.cpu_limiter_controller.as_mut() {
                Some(controller) => self
                    .cpu_limiter_manager
                    .paused(controller, &mut self.action_log),
                None => CpuLimiterSnapshot {
                    enabled: true,
                    observation_paused: true,
                    ..Default::default()
                },
            };
        }
        if self.cpu_limiter_controller.is_none()
            && !feature_refresh_required(
                settings,
                settings.cpu_limiter.enabled && has_duty_cycle_limits(&settings.cpu_limiter),
            )
        {
            return CpuLimiterSnapshot {
                enabled: settings.general.enabled && settings.cpu_limiter.enabled,
                ..Default::default()
            };
        }
        let controller = match self.cpu_limiter_controller.as_mut() {
            Some(controller) => controller,
            None => match CpuLimiterController::new(Arc::clone(&self.app_suspension_controller)) {
                Ok(controller) => self.cpu_limiter_controller.insert(controller),
                Err(error) => {
                    return CpuLimiterSnapshot {
                        enabled: settings.general.enabled && settings.cpu_limiter.enabled,
                        last_error: Some(error),
                        ..Default::default()
                    };
                }
            },
        };
        let affinity_targets = self
            .cpu_allocation_coordinator
            .policy_managed_processes(ControlOwner::CpuLimiter)
            .map(|process| process.key())
            .collect();
        self.cpu_limiter_manager.update(
            controller,
            DutyLimiterCycle {
                process_guard: &settings.advanced.process_guard,
                settings: &settings.cpu_limiter,
                automation_enabled: settings.general.enabled,
                allow_cross_session_process_control: settings
                    .general
                    .allow_cross_session_process_control,
                affinity_targets: &affinity_targets,
            },
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_cpu_allocation_reconciliation(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Settings,
        observations: &mut CycleObservations,
        reconciliation: CpuAllocationReconciliation,
    ) {
        let topology = observations.cpu_topology();
        let summary = self.cpu_allocation_coordinator.reconcile_pending(
            topology.as_deref().map_err(String::as_str),
            settings.general.allow_cross_session_process_control,
            reconciliation == CpuAllocationReconciliation::IncludeReleaseRetries,
        );
        record_cpu_allocation_reconciliation(summary, &mut self.action_log);
        if let Some(status) = self.cpu_sets_soft_manager.take_settled_release_status(
            &self.cpu_allocation_coordinator,
            ControlOwner::CpuSetsSoft,
        ) {
            update_cpu_sets_soft_status(shared, status);
        }
        if let Some(status) = self
            .processor_affinity_hard_manager
            .take_settled_release_status(
                &self.cpu_allocation_coordinator,
                ControlOwner::ProcessorAffinityHard,
            )
        {
            update_processor_affinity_hard_status(shared, status);
        }
    }

    pub(super) fn cpu_allocation_immediate_reconciliation_pending(&self) -> bool {
        self.cpu_allocation_coordinator
            .has_pending_immediate_reconciliation()
    }

    pub(super) fn cpu_allocation_release_retry_pending(&self) -> bool {
        self.cpu_allocation_coordinator.has_pending_release_retry()
    }

    pub(super) fn run_by_running_app_update(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
    ) -> Option<ByRunningAppSnapshot> {
        self.by_running_app_manager.update(
            &settings.by_running_app,
            &settings.advanced.process_guard,
            settings.general.enabled,
            observations,
        )
    }

    pub(super) fn run_adaptive_engine_process_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        alternate_cpu_allocation_profile: Option<&Settings>,
        observations: &mut CycleObservations,
    ) -> AdaptiveEngineProcessSnapshot {
        if waiting_for_power_source {
            return self
                .adaptive_engine_process_manager
                .pause_for_unknown_power_source(
                    &mut self.cpu_allocation_coordinator,
                    &mut self.priority_efficiency_controller,
                    &mut self.action_log,
                );
        }
        if bottleneck_classifier_required(settings) {
            self.refresh_cpu_usage();
        }
        let foreground_process_id = observations.foreground_process_id();
        let explicit_cpu_allocation_rules =
            explicit_cpu_allocation_rules(settings, alternate_cpu_allocation_profile);
        let policy = &settings.adaptive_engine_process;
        let automation_enabled = settings.general.enabled && settings.adaptive_engine.enabled;
        let user_idle_for = (automation_enabled
            && policy.cpu_pressure_restraint_enabled
            && policy.pause_restraint_when_idle)
            .then(crate::platform::windows::input_idle::idle_for)
            .flatten();
        self.adaptive_engine_process_manager.update(
            AdaptiveEngineProcessUpdate {
                process_guard: &settings.advanced.process_guard,
                settings: policy,
                automation_enabled,
                allow_cross_session_process_control: settings
                    .general
                    .allow_cross_session_process_control,
                foreground_process_id,
                total_cpu_usage_percent: self.cpu_usage.percent,
                user_idle_for,
                excluded_process_id: self.by_running_app_manager.active_process_id(),
                explicit_cpu_allocation_rules: &explicit_cpu_allocation_rules,
                observations,
            },
            &mut self.cpu_allocation_coordinator,
            &mut self.priority_efficiency_controller,
            &mut self.action_log,
        )
    }

    pub(super) fn verified_restraint_targets(
        &self,
    ) -> impl Iterator<Item = crate::control::process::ProcessTargetKey> + '_ {
        self.priority_efficiency_controller
            .adaptive_restraint_processes()
            .filter(|(_, state)| *state == AdaptiveRestraintState::Verified)
            .map(|(process, _)| process.key())
    }

    /// Returns whether the restraint audit changed without an Adaptive Engine pass.
    pub(super) fn publish_adaptive_engine_process_status(
        &mut self,
        shared: &SharedAutomationState,
        source: PowerSourceProfile,
        restraint_settings: Option<&Settings>,
        status: Option<AdaptiveEngineProcessSnapshot>,
    ) -> bool {
        if status.is_none()
            && self.adaptive_restraint_processes.is_none()
            && !self
                .priority_efficiency_controller
                .has_adaptive_restraint_claims()
            && self
                .cpu_allocation_coordinator
                .adaptive_episode_placement_processes()
                .next()
                .is_none()
        {
            return false;
        }

        let audit_changed = {
            let processes = self
                .priority_efficiency_controller
                .adaptive_restraint_processes()
                .chain(
                    self.cpu_allocation_coordinator
                        .adaptive_episode_placement_processes()
                        .map(|process| (process, AdaptiveRestraintState::PlacementVerified)),
                );
            let previous = self
                .adaptive_restraint_processes
                .as_deref()
                .unwrap_or_default();
            let changed = !processes
                .clone()
                .eq(previous.iter().map(|row| (&row.process, row.state)));
            if changed {
                let mut processes = processes.peekable();
                self.adaptive_restraint_processes = processes.peek().is_some().then(|| {
                    processes
                        .map(|(process, state)| AdaptiveRestraintProcess {
                            process: process.clone(),
                            state,
                        })
                        .collect::<Arc<[_]>>()
                });
            }
            changed
        };
        let restraint_failures = (audit_changed || status.is_some())
            .then(|| self.reconcile_adaptive_restraint_actions(restraint_settings));
        let Some(mut status) = status else {
            if audit_changed {
                update_feature_status(
                    shared,
                    self.adaptive_restraint_processes.clone(),
                    |features| &features.adaptive_engine_process.restraint_processes,
                    |features| &mut features.adaptive_engine_process.restraint_processes,
                );
            }
            return audit_changed;
        };
        status.restraint_processes = self.adaptive_restraint_processes.clone();
        status.source = (!status.waiting_for_power_source).then_some(source);
        if let Some((count, error)) = restraint_failures {
            status.failed_processes += count;
            status.last_error = status.last_error.or(error);
        }
        if status.enabled && !status.observation_paused {
            let owner = ControlOwner::AdaptiveEngine;
            status.adjusted_processes = self
                .priority_efficiency_controller
                .policy_managed_processes(owner)
                .chain(
                    self.cpu_allocation_coordinator
                        .policy_managed_processes(owner),
                )
                .collect::<BTreeSet<_>>()
                .len();
        }
        update_adaptive_engine_process_status(shared, status);
        false
    }

    fn reconcile_adaptive_restraint_actions(
        &mut self,
        settings: Option<&Settings>,
    ) -> (usize, Option<String>) {
        let settings = settings.filter(|settings| {
            settings.general.enabled
                && settings.adaptive_engine.enabled
                && settings
                    .adaptive_engine_process
                    .cpu_pressure_restraint_enabled
                && !settings
                    .adaptive_engine_process
                    .placement_only_restraint_enabled()
        });
        let io_priority = settings.and_then(|settings| {
            match settings.adaptive_engine_process.restraint_io_priority {
                AdaptiveRestraintIoPriority::Unchanged => None,
                AdaptiveRestraintIoPriority::Low => Some(ProcessIoPriority::Low),
                AdaptiveRestraintIoPriority::VeryLow => Some(ProcessIoPriority::VeryLow),
            }
        });
        let energy_efficient_scheduling = settings.is_some_and(|settings| {
            settings
                .adaptive_engine_process
                .restraint_energy_efficient_scheduling
        });
        let track_io =
            io_priority.is_some() || self.io_priority_controller.has_adaptive_restraint_state();
        let track_power = energy_efficient_scheduling
            || self
                .priority_efficiency_controller
                .has_adaptive_restraint_power_state();
        if !track_io && !track_power {
            return (0, None);
        }
        let allow_cross_session =
            settings.is_some_and(|settings| settings.general.allow_cross_session_process_control);
        let verified = self
            .adaptive_restraint_processes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|row| {
                row.state == AdaptiveRestraintState::Verified
                    && settings
                        .is_none_or(|s| !s.advanced.process_guard.excludes(&row.process.name))
            });
        let owner = ControlOwner::AdaptiveEngine;
        if track_io {
            let episodes = verified.clone().map(|row| row.process.key()).collect();
            let empty = BTreeSet::new();
            let eligible = if io_priority.is_some() {
                &episodes
            } else {
                &empty
            };
            let summary = self
                .io_priority_controller
                .reconcile_adaptive_restraint_targets(eligible, &episodes);
            record_adaptive_io_releases(&mut self.action_log, summary);
        }
        let mut pending = self.io_priority_controller.policy_release_failures(owner);
        let mut last_error = pending.next().map(|(_, error)| error.to_string());
        let mut failed = usize::from(last_error.is_some()) + pending.count();
        let mut power_targets = BTreeSet::new();
        if io_priority.is_some() || energy_efficient_scheduling {
            for row in verified {
                let process = &row.process;
                let target = || process.target();
                if let Some(priority) = io_priority {
                    let claim = IoPriorityClaim {
                        target: target(),
                        owner,
                        priority,
                        preservation: IoPriorityPreservation::PreserveLower,
                    };
                    match self
                        .io_priority_controller
                        .apply_policy_claim(claim, allow_cross_session)
                    {
                        Ok(IoPriorityApplyOutcome::Applied) => self.action_log.record(
                            ActionLogFeature::AdaptiveEngine,
                            Some(process.id),
                            &process.name,
                            ActionLogResult::Applied,
                            "Lowered I/O priority during CPU Pressure Restraint.",
                        ),
                        Ok(_) | Err(ProcessControlError::ProcessExited) => {}
                        Err(error) => {
                            failed += 1;
                            last_error.get_or_insert_with(|| {
                                format!(
                                    "Could not lower I/O priority for {}: {error}",
                                    process.name
                                )
                            });
                        }
                    }
                }
                if energy_efficient_scheduling {
                    match self
                        .priority_efficiency_controller
                        .apply_adaptive_restraint_power(target(), allow_cross_session)
                    {
                        Ok(ProcessPropertyApplyOutcome::Applied) => {
                            power_targets.insert(process.key());
                            self.action_log.record(
                                ActionLogFeature::AdaptiveEngine,
                                Some(process.id),
                                &process.name,
                                ActionLogResult::Applied,
                                "Enabled energy-efficient scheduling during CPU Pressure Restraint.",
                            );
                        }
                        Ok(
                            ProcessPropertyApplyOutcome::Unchanged
                            | ProcessPropertyApplyOutcome::Preserved,
                        ) => {
                            power_targets.insert(process.key());
                        }
                        Ok(ProcessPropertyApplyOutcome::Shadowed)
                        | Err(ProcessControlError::ProcessExited) => {}
                        Err(error) => {
                            failed += 1;
                            last_error.get_or_insert_with(|| {
                                format!(
                                    "Could not enable energy-efficient scheduling for {}: {error}",
                                    process.name
                                )
                            });
                        }
                    }
                }
            }
        }
        if track_power {
            let summary = self
                .priority_efficiency_controller
                .release_adaptive_restraint_power_except(&power_targets);
            record_adaptive_power_releases(&mut self.action_log, summary);
            for failure in self
                .priority_efficiency_controller
                .adaptive_restraint_power_release_failures()
            {
                failed += 1;
                last_error.get_or_insert_with(|| failure.error.to_string());
            }
        }
        (failed, last_error)
    }

    pub(super) fn reset_bottleneck_classifier(&mut self) -> BottleneckSnapshot {
        self.bottleneck_classifier.reset()
    }

    pub(super) fn run_bottleneck_classifier_update(&mut self) -> BottleneckSnapshot {
        self.refresh_cpu_usage();
        self.bottleneck_classifier.sample(self.cpu_usage.percent)
    }

    pub(super) fn run_adaptive_power_plan_update(
        &mut self,
        settings: &Settings,
        restraint_source: Option<PowerSourceProfile>,
        observations: &mut CycleObservations,
    ) {
        let result = if adaptive_power_plan_required(settings) && settings.general.enabled {
            self.refresh_cpu_usage();
            let (focus_or_launch, foreground_cpu_percent) = self
                .sample_adaptive_power_foreground(&settings.advanced.process_guard, observations);
            let minimum_percent_class0 = settings.adaptive_engine.restraint_core_parking_min;
            let configured_class1 = settings.adaptive_engine.restraint_core_parking_min_class1;
            let restraint_core_parking = restraint_source
                .filter(|_| {
                    (minimum_percent_class0 > 0 || configured_class1 > 0)
                        && settings.adaptive_engine.enabled
                        && settings
                            .adaptive_engine_process
                            .cpu_pressure_restraint_enabled
                        && !settings
                            .adaptive_engine_process
                            .placement_only_restraint_enabled()
                        && self
                            .priority_efficiency_controller
                            .adaptive_restraint_processes()
                            .any(|(_, state)| state == AdaptiveRestraintState::Verified)
                })
                .and_then(|source| {
                    if configured_class1 > 0
                        && self.adaptive_class1_core_parking_supported.is_none()
                    {
                        self.adaptive_class1_core_parking_supported =
                            observations.cpu_topology().ok().map(|topology| {
                                topology
                                    .processors()
                                    .iter()
                                    .any(|processor| processor.efficiency_class == 1)
                            });
                    }
                    let minimum_percent_class1 =
                        if self.adaptive_class1_core_parking_supported == Some(true) {
                            configured_class1
                        } else {
                            0
                        };
                    (minimum_percent_class0 > 0 || minimum_percent_class1 > 0).then_some(
                        RestraintCoreParking {
                            source,
                            minimum_percent_class0,
                            minimum_percent_class1,
                        },
                    )
                });
            self.update_adaptive_power_plan(
                &settings.adaptive_engine,
                focus_or_launch,
                foreground_cpu_percent,
                restraint_core_parking,
            )
        } else {
            self.reset_adaptive_power_demand();
            self.adaptive_foreground_identity = None;
            if self.power_plan_controller.has_pending_cleanup() {
                self.power_plan_controller.release_adaptive(Instant::now())
            } else {
                Ok(())
            }
        };
        self.adaptive_processor_power_error =
            result.err().map(AdaptiveProcessorPowerError::Operation);
    }

    pub(super) fn wait_for_adaptive_power_plan_source(
        &mut self,
    ) -> Result<(), ActivePlanCheckError> {
        self.io_monitor.release_handles();
        self.power_plan_controller
            .clear_adaptive_restraint_core_parking(Instant::now())?;
        self.refresh_active_plan(false)
    }

    fn reset_adaptive_power_demand(&mut self) {
        self.adaptive_foreground_cpu_history = ForegroundCpuHistory::default();
        self.per_processor_cpu_monitor = PerProcessorUsageMonitor::default();
        self.io_monitor = IoUsageMonitor::default();
        self.adaptive_io_usage = IoUsageSnapshot::default();
        self.next_adaptive_io_refresh = None;
    }

    fn sample_adaptive_power_foreground(
        &mut self,
        process_guard: &ProcessGuardSettings,
        observations: &mut CycleObservations,
    ) -> (bool, Option<f32>) {
        let Some(id) = observations.foreground_process_id() else {
            self.adaptive_foreground_identity = None;
            self.adaptive_foreground_cpu_history = ForegroundCpuHistory::default();
            return (false, None);
        };
        let Ok(processes) = observations.foreground_process_ancestry(id) else {
            self.adaptive_foreground_cpu_history = ForegroundCpuHistory::default();
            return (false, None);
        };
        let workload = observations.adaptive_workload(&processes);
        let cpu_sample = observations.adaptive_cpu_sample(&workload);
        let identity = workload.get(&id).map(|&creation| (id, creation));
        let foreground_cpu_percent = self
            .adaptive_foreground_cpu_history
            .update(workload, cpu_sample);
        let changed = identity.is_some() && identity != self.adaptive_foreground_identity;
        if identity.is_some() {
            self.adaptive_foreground_identity = identity;
        }
        let launch = identity.is_some_and(|(_, creation)| {
            processes
                .iter()
                .find(|process| process.id == id)
                .is_some_and(|process| {
                    adaptive_power_launch_eligible(process, creation, process_guard)
                })
        });
        (changed || launch, foreground_cpu_percent)
    }

    fn update_adaptive_power_plan(
        &mut self,
        settings: &AdaptiveEngineSettings,
        focus_or_launch: bool,
        foreground_cpu_percent: Option<f32>,
        restraint_core_parking: Option<RestraintCoreParking>,
    ) -> Result<(), String> {
        let now = Instant::now();
        if self.adaptive_processor_topology.is_empty() {
            self.adaptive_processor_topology = cpu_allocation::logical_processors();
        }
        let processor_demand = self
            .per_processor_cpu_monitor
            .sample()
            .map(|usage| adaptive_processor_demand(&usage, &self.adaptive_processor_topology))
            .unwrap_or_default();
        let demand = AdaptivePowerDemand {
            focus_and_launch_profile_active: focus_or_launch,
            total_cpu_percent: self.cpu_usage.percent,
            peak_cpu_percent: processor_demand.peak_cpu_percent,
            performance_peak_cpu_percent: processor_demand.performance_peak_cpu_percent,
            efficiency_peak_cpu_percent: processor_demand.efficiency_peak_cpu_percent,
            foreground_cpu_percent,
            io_bytes_per_second: None,
        };
        let mut desired_profile = AdaptivePowerProfile::for_demand(demand);
        if desired_profile == AdaptivePowerProfile::Idle {
            if self
                .next_adaptive_io_refresh
                .is_none_or(|refresh_at| now >= refresh_at)
            {
                self.adaptive_io_usage = self.io_monitor.sample();
                self.next_adaptive_io_refresh = Some(now + ADAPTIVE_IO_REFRESH_INTERVAL);
            }
            desired_profile = AdaptivePowerProfile::for_demand(AdaptivePowerDemand {
                io_bytes_per_second: self.adaptive_io_usage.bytes_per_second,
                ..demand
            });
        } else {
            // I/O can only raise Idle to Responsive. Restart its baseline when needed;
            // the power controller's deescalation delay exceeds the sampling interval.
            self.io_monitor = IoUsageMonitor::default();
            self.adaptive_io_usage = IoUsageSnapshot::default();
            self.next_adaptive_io_refresh = None;
        }
        let has_efficiency_cores = self
            .adaptive_processor_topology
            .iter()
            .any(|processor| processor.kind == LogicalProcessorKind::Efficiency);

        self.power_plan_controller
            .reconcile_adaptive(
                AdaptivePowerPlanRequest {
                    profile: desired_profile,
                    baseline: settings.base_processor_policy.normalized(),
                    has_efficiency_cores,
                    background_pressure_profile: settings.background_pressure_profile,
                    focus_and_launch_profile: settings.focus_and_launch_profile,
                    restraint_core_parking,
                },
                now,
            )
            .map(|_| ())
    }

    pub(super) fn run_io_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> IoPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .io_priority_manager
                .pause_for_power_source(&mut self.io_priority_controller, &mut self.action_log);
        }
        self.io_priority_manager.update(
            &mut self.io_priority_controller,
            &settings.io_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_process_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> ProcessPrioritySnapshot {
        if waiting_for_power_source {
            return self.process_priority_manager.pause_for_power_source(
                &mut self.priority_efficiency_controller,
                &mut self.action_log,
            );
        }
        self.process_priority_manager.update(
            &mut self.priority_efficiency_controller,
            &settings.process_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_thread_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> ThreadPrioritySnapshot {
        if waiting_for_power_source {
            return self.thread_priority_manager.pause_for_power_source(
                &mut self.thread_priority_controller,
                &mut self.action_log,
            );
        }
        self.thread_priority_manager.update(
            &mut self.thread_priority_controller,
            &settings.thread_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_dynamic_priority_boost_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> DynamicPriorityBoostSnapshot {
        if waiting_for_power_source {
            return self.dynamic_priority_boost_manager.pause_for_power_source(
                &mut self.dynamic_priority_boost_controller,
                &mut self.action_log,
            );
        }
        self.dynamic_priority_boost_manager.update(
            &mut self.dynamic_priority_boost_controller,
            &settings.dynamic_priority_boost,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    fn restore_process_list_setting(
        &mut self,
        target: &ProcessActionTarget,
        expected: ProcessListSetting,
        settings: &Settings,
    ) -> Result<bool, ProcessControlError> {
        let allow = settings.general.allow_cross_session_process_control;
        let guard = &settings.advanced.process_guard;
        match expected {
            ProcessListSetting::ProcessPriority(value) => self
                .priority_efficiency_controller
                .restore_process_list_priority(target, value, allow, guard),
            ProcessListSetting::EfficiencyMode(value) => self
                .priority_efficiency_controller
                .restore_process_list_efficiency_mode(target, value, allow, guard),
            ProcessListSetting::DynamicPriorityBoost(value) => self
                .dynamic_priority_boost_controller
                .restore_process_list_action(target, value, allow, guard),
            ProcessListSetting::ThreadPriority(value) => self
                .thread_priority_controller
                .restore_process_list_action(target, value, allow, guard),
            ProcessListSetting::IoPriority(value) => self
                .io_priority_controller
                .restore_process_list_action(target, value, allow, guard),
            ProcessListSetting::GpuPriority(value) => self
                .gpu_priority_controller
                .restore_process_list_action(target, value, allow, guard),
            ProcessListSetting::MemoryPriority(value) => self
                .memory_priority_controller
                .restore_process_list_action(target, value, allow, guard),
        }
    }

    pub(super) fn run_process_control_commands(
        &mut self,
        shared: &SharedAutomationState,
        commands: VecDeque<ProcessControlCommand>,
        observations: &mut CycleObservations,
    ) -> ProcessControlCommandStatuses {
        let mut statuses = ProcessControlCommandStatuses::default();
        for command in commands {
            // A guard may have been saved while this command waited behind other work.
            let current = {
                let state = shared.lock_state();
                if state.stop_requested {
                    command.reject(RuntimeCommandError::RuntimeStopped);
                    continue;
                }
                Arc::clone(&state.settings)
            };
            let settings = current.as_ref();
            match command {
                ProcessControlCommand::ProcessPriority {
                    targets,
                    priority,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.priority_efficiency_controller
                                .apply_process_list_priority(
                                    &target,
                                    priority,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::EfficiencyMode {
                    targets,
                    enabled,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.priority_efficiency_controller
                                .apply_process_list_efficiency_mode(
                                    &target,
                                    enabled,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::DynamicPriorityBoost {
                    targets,
                    state,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.dynamic_priority_boost_controller
                                .apply_process_list_action(
                                    &target,
                                    state,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::ThreadPriority {
                    targets,
                    priority,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.thread_priority_controller
                                .apply_process_list_action(
                                    &target,
                                    priority,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::IoPriority {
                    targets,
                    priority,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.io_priority_controller
                                .apply_process_list_action(
                                    &target,
                                    priority,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::GpuPriority {
                    targets,
                    priority,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.gpu_priority_controller
                                .apply_process_list_action(
                                    &target,
                                    priority,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::MemoryPriority {
                    targets,
                    priority,
                    result,
                } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.memory_priority_controller
                                .apply_process_list_action(
                                    &target,
                                    priority,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                )
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::RestoreProcessListSetting {
                    targets,
                    expected,
                    result,
                } => {
                    let results: Vec<_> = targets
                        .into_iter()
                        .filter_map(|target| {
                            let restored =
                                target
                                    .map_err(|error| error.to_string())
                                    .and_then(|target| {
                                        self.restore_process_list_setting(
                                            &target, expected, settings,
                                        )
                                        .map_err(|error| error.to_string())
                                    });
                            restored.map(|changed| changed.then_some(())).transpose()
                        })
                        .collect();
                    let batch = if results.is_empty() {
                        Err(RuntimeCommandError::InvalidRequest(
                            t!("process_list.no_override_to_restore").into_owned(),
                        ))
                    } else {
                        Ok(ProcessControlBatchResult { results })
                    };
                    let _ = result.try_send(batch);
                }
                ProcessControlCommand::AppSuspension {
                    targets,
                    suspend,
                    result,
                } => {
                    match self.with_app_suspension(|manager, controller, action_log| {
                        targets
                            .into_iter()
                            .map(|target| {
                                let target = target.map_err(|error| error.to_string())?;
                                manager.apply_manual_process_action(
                                    controller,
                                    &target,
                                    suspend,
                                    settings.general.allow_cross_session_process_control,
                                    &settings.advanced.process_guard,
                                    action_log,
                                )
                            })
                            .collect()
                    }) {
                        Ok(results) => {
                            let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                        }
                        Err(error) => {
                            let _ = result.try_send(Err(RuntimeCommandError::CommandFailed(error)));
                        }
                    }
                }
                ProcessControlCommand::AppSuspensionPathAction {
                    executable_path,
                    freeze,
                    result,
                } => {
                    let (status, reply) = if freeze {
                        let status = self.run_app_suspension_update(
                            settings,
                            std::slice::from_ref(&executable_path),
                            observations,
                        );
                        let reply = self
                            .app_suspension_manager
                            .manual_freeze_result(&executable_path)
                            .map(|()| status.clone())
                            .map_err(|error| {
                                RuntimeCommandError::CommandFailed(
                                    if !status.enabled
                                        || status.unsupported
                                        || status.status_unknown
                                    {
                                        status.status.to_string()
                                    } else {
                                        error
                                    },
                                )
                            });
                        (status, reply)
                    } else {
                        self.with_app_suspension(|manager, controller, action_log| {
                            let status = manager.release_suspended_path_for_user_intent(
                                controller,
                                Path::new(&executable_path),
                                action_log,
                            );
                            let status = app_suspension_release_status(status, settings);
                            let reply = match &status.last_error {
                                Some(error) => {
                                    Err(RuntimeCommandError::CommandFailed(error.clone()))
                                }
                                None => Ok(status.clone()),
                            };
                            (app_suspension_status_with_retry(status, controller), reply)
                        })
                        .unwrap_or_else(|error| {
                            let status = app_suspension_release_status(
                                app_suspension_lock_failure(error.clone()),
                                settings,
                            );
                            (status, Err(RuntimeCommandError::CommandFailed(error)))
                        })
                    };
                    let _ = result.try_send(reply);
                    statuses.app_suspension = Some(status);
                }
                ProcessControlCommand::MemoryTrim { result } => {
                    let status = self.run_memory_trim_now(settings, observations);
                    let reply = match &status.status {
                        MemoryTrimStatus::Error(error) => {
                            Err(RuntimeCommandError::CommandFailed(error.clone()))
                        }
                        _ => Ok(status.clone()),
                    };
                    let _ = result.try_send(reply);
                    statuses.memory_trim = Some(status);
                }
                ProcessControlCommand::ProcessMemoryTrim { targets, result } => {
                    let results = targets
                        .into_iter()
                        .map(|target| {
                            let target = target.map_err(|error| error.to_string())?;
                            self.run_process_memory_trim(&target, settings)
                        })
                        .collect();
                    let _ = result.try_send(Ok(ProcessControlBatchResult { results }));
                }
                ProcessControlCommand::TemporarySleepPrevention(command) => {
                    statuses.temporary_sleep_prevention.push(command)
                }
                ProcessControlCommand::StopProcesses { targets, result } => {
                    self.keep_running.pause_targets(
                        &targets,
                        PauseReason::IntentionalStop,
                        &settings.advanced.process_guard,
                    );
                    let outcome = self.process_termination_controller.terminate_batch(
                        targets,
                        settings.general.allow_cross_session_process_control,
                        &settings.advanced.process_guard,
                    );
                    let _ = result.try_send(Ok(outcome));
                }
                ProcessControlCommand::StopTreeIntent { roots } => {
                    self.keep_running.pause_targets(
                        &roots,
                        PauseReason::IntentionalStop,
                        &settings.advanced.process_guard,
                    );
                }
                ProcessControlCommand::KeepRunningResume { executable_path } => {
                    self.keep_running.resume(&executable_path);
                }
                ProcessControlCommand::SwitchPowerPlan { guid, result } => {
                    let _ = result.try_send(self.switch_power_plan(settings, &guid));
                }
            }
        }
        statuses
    }

    fn release_guarded_process_list(&mut self, guard: &ProcessGuardSettings) {
        self.dynamic_priority_boost_controller
            .queue_guarded_process_list_releases(guard);
        self.gpu_priority_controller
            .queue_guarded_process_list_releases(guard);
        self.thread_priority_controller
            .queue_guarded_process_list_releases(guard);
        self.memory_priority_controller
            .queue_guarded_process_list_releases(guard);
        for failure in self
            .priority_efficiency_controller
            .release_guarded_process_list(guard)
            .failures
        {
            self.action_log.record(
                if failure.property == "Process Priority" {
                    ActionLogFeature::ProcessPriority
                } else {
                    ActionLogFeature::EfficiencyMode
                },
                Some(failure.process_id),
                failure.process_name,
                ActionLogResult::Failed,
                failure.error.to_string(),
            );
        }
        for failure in self
            .io_priority_controller
            .release_guarded_process_list(guard)
            .failures
        {
            self.action_log.record(
                ActionLogFeature::IoPriority,
                Some(failure.process_id),
                failure.process_name,
                ActionLogResult::Failed,
                failure.error.to_string(),
            );
        }
    }

    pub(super) fn retry_control_releases(
        &mut self,
        shared: &SharedAutomationState,
        now: Instant,
    ) -> Option<String> {
        fn current_feature_status<T: Clone>(
            shared: &SharedAutomationState,
            select: impl FnOnce(&RuntimeFeatureStatus) -> &T,
        ) -> T {
            select(&shared.lock_state().status.feature_status).clone()
        }

        let process_failure = |property, process_name, process_id, error| {
            format!("{property} restoration failed for {process_name} ({process_id}): {error}")
        };
        let retries = self
            .priority_efficiency_controller
            .retry_pending_releases(now);
        if retries.process_priority_restored.is_some()
            || self
                .process_priority_manager
                .reported_release_is_resolved(&self.priority_efficiency_controller)
        {
            let status = current_feature_status(shared, |features| &features.process_priority);
            update_process_priority_status(
                shared,
                self.process_priority_manager.report_release_retry(
                    &self.priority_efficiency_controller,
                    retries.process_priority_restored.unwrap_or_default(),
                    status,
                    &mut self.action_log,
                ),
            );
        }
        let refresh_efficiency_mode = retries.efficiency_mode.is_some()
            || self
                .efficiency_mode_manager
                .reported_release_is_resolved(&self.priority_efficiency_controller);
        if let Some(summary) = retries.efficiency_mode {
            EfficiencyModeManager::record_release_summary(
                summary,
                &mut self.action_log,
                "efficiency_mode.release_reason_retry_completed",
            );
        }
        if refresh_efficiency_mode {
            let status = current_feature_status(shared, |features| &features.efficiency_mode);
            update_efficiency_mode_status(
                shared,
                self.efficiency_mode_manager
                    .with_release_status(&self.priority_efficiency_controller, status),
            );
        }
        if let Some(summary) = retries.adaptive_restraint_power {
            record_adaptive_power_releases(&mut self.action_log, summary);
        }
        let mut errors = retries
            .other
            .failures
            .into_iter()
            .map(|failure| {
                process_failure(
                    failure.property,
                    failure.process_name,
                    failure.process_id,
                    failure.error,
                )
            })
            .collect::<Vec<_>>();
        if self.thread_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let summary = self.thread_priority_controller.retry_pending_releases(now);
            let status = current_feature_status(shared, |features| &features.thread_priority);
            update_thread_priority_status(
                shared,
                self.thread_priority_manager.report_release_retry(
                    &self.thread_priority_controller,
                    summary,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        if self.io_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let retries = self.io_priority_controller.retry_pending_releases(now);
            record_adaptive_io_releases(&mut self.action_log, retries.adaptive_engine);
            errors.extend(retries.process_list.failures.into_iter().map(|failure| {
                process_failure(
                    "I/O Priority",
                    failure.process_name,
                    failure.process_id,
                    failure.error,
                )
            }));
            let status = current_feature_status(shared, |features| &features.io_priority);
            update_io_priority_status(
                shared,
                self.io_priority_manager.report_release_retry(
                    &self.io_priority_controller,
                    retries.static_policy,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        if self.gpu_priority_controller.release_retry_delay(now) == Some(Duration::ZERO) {
            let summary = self.gpu_priority_controller.retry_pending_releases(now);
            let status = current_feature_status(shared, |features| &features.gpu_priority);
            update_gpu_priority_status(
                shared,
                self.gpu_priority_manager.report_release_retry(
                    &self.gpu_priority_controller,
                    summary,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        let memory_retry_due =
            self.memory_priority_controller.release_retry_delay(now) == Some(Duration::ZERO);
        let memory_retries = self.memory_priority_controller.retry_pending_releases(now);
        for (owner, count) in memory_retries.restored_by_owner {
            let feature = match owner {
                MemoryPriorityReleaseOwner::MemoryPriority => ActionLogFeature::MemoryPriority,
                MemoryPriorityReleaseOwner::AdaptiveEngine => ActionLogFeature::AdaptiveEngine,
            };
            MemoryPriorityManager::record_restoration(
                &mut self.action_log,
                feature,
                count,
                "restoration retry completed",
            );
        }
        errors.extend(
            memory_retries
                .failures
                .into_iter()
                .filter(|failure| {
                    failure.pending_owner != Some(MemoryPriorityReleaseOwner::MemoryPriority)
                })
                .map(|failure| {
                    process_failure(
                        "Memory Priority",
                        failure.process_name,
                        failure.process_id,
                        failure.error,
                    )
                }),
        );
        if memory_retry_due {
            let status = current_feature_status(shared, |features| &features.memory_priority);
            update_feature_status(
                shared,
                self.memory_priority_manager
                    .with_static_release_status(&self.memory_priority_controller, status),
                |features| &features.memory_priority,
                |features| &mut features.memory_priority,
            );
        }
        if self
            .dynamic_priority_boost_controller
            .release_retry_delay(now)
            == Some(Duration::ZERO)
        {
            let summary = self
                .dynamic_priority_boost_controller
                .retry_pending_releases(now);
            let status =
                current_feature_status(shared, |features| &features.dynamic_priority_boost);
            update_dynamic_priority_boost_status(
                shared,
                self.dynamic_priority_boost_manager.report_release_retry(
                    &self.dynamic_priority_boost_controller,
                    summary,
                    status,
                    &mut self.action_log,
                ),
            );
        }
        if let Err(error) = self.power_plan_controller.retry_pending_cleanup(now) {
            self.adaptive_processor_power_error =
                Some(AdaptiveProcessorPowerError::CleanupRetry(error));
        }
        (!errors.is_empty()).then(|| errors.join("; "))
    }

    pub(super) fn control_release_retry_delay(&self, now: Instant) -> Option<Duration> {
        [
            self.priority_efficiency_controller.release_retry_delay(now),
            self.thread_priority_controller.release_retry_delay(now),
            self.io_priority_controller.release_retry_delay(now),
            self.gpu_priority_controller.release_retry_delay(now),
            self.memory_priority_controller.release_retry_delay(now),
            self.dynamic_priority_boost_controller
                .release_retry_delay(now),
            self.power_plan_controller.cleanup_retry_delay(now),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn has_managed_process_control_state(&self) -> bool {
        let app_suspension_active = self.app_suspension_active();
        self.power_plan_controller.has_pending_cleanup()
            || self.power_plan_controller.has_temporary_plan()
            || self.cpu_allocation_coordinator.has_managed_state()
            || self.cpu_allocation_coordinator.has_pending_reconciliation()
            || self.dynamic_priority_boost_controller.has_managed_state()
            || self.thread_priority_controller.has_managed_state()
            || self.io_priority_controller.has_managed_state()
            || self.gpu_priority_controller.has_managed_state()
            || self.memory_priority_controller.has_managed_state()
            || self.priority_efficiency_controller.has_managed_state()
            || self
                .cpu_limiter_controller
                .as_ref()
                .is_some_and(CpuLimiterController::has_managed_state)
            || app_suspension_active
            || self.keep_running.has_pending()
    }

    pub(super) fn cpu_limiter_release_pending(&self) -> bool {
        self.cpu_limiter_manager.release_pending() || self.affinity_limiter.release_pending()
    }

    pub(super) fn cpu_limiter_release_in_progress(&self) -> bool {
        self.cpu_limiter_controller
            .as_ref()
            .is_some_and(CpuLimiterController::release_in_progress)
    }

    pub(super) fn app_suspension_active(&self) -> bool {
        self.app_suspension_controller
            .lock()
            .map_or(true, |controller| {
                self.app_suspension_manager
                    .has_suspended_processes(&controller)
            })
    }

    pub(super) fn adaptive_power_plan_managed(&self) -> bool {
        self.power_plan_controller.has_pending_cleanup()
    }

    pub(super) fn adaptive_power_plan_waiting_for_source(&self) -> bool {
        self.last_settings.as_ref().is_some_and(|observed| {
            adaptive_power_plan_waits_for_source(&observed.configured, observed.plugged_in)
        })
    }

    pub(super) fn has_temporary_power_plan(&self) -> bool {
        self.power_plan_controller.has_temporary_plan()
    }

    pub(super) fn paused_cpu_load_readback_delay(
        &self,
        settings: &Settings,
        plugged_in: Option<bool>,
        now: Instant,
    ) -> Option<Duration> {
        if matches!(
            ordinary_power_plan_stop(settings, plugged_in),
            Some((DecisionState::PausedWhilePluggedIn, _))
        ) {
            self.power_plan_controller
                .idle_active_plan_refresh_delay(now)
        } else {
            None
        }
    }

    pub(super) fn temporary_power_plan_retry_delay(&self) -> Option<Duration> {
        self.power_plan_controller.temporary_release_retry_delay()
    }

    pub(super) fn run_gpu_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> GpuPrioritySnapshot {
        if waiting_for_power_source {
            return self
                .gpu_priority_manager
                .pause_for_power_source(&mut self.gpu_priority_controller, &mut self.action_log);
        }
        self.gpu_priority_manager.update(
            &mut self.gpu_priority_controller,
            &settings.gpu_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_memory_priority_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> MemoryPrioritySnapshot {
        if waiting_for_power_source {
            return self.memory_priority_manager.pause_for_power_source(
                &mut self.memory_priority_controller,
                &mut self.action_log,
            );
        }
        self.memory_priority_manager.update_rules(
            &mut self.memory_priority_controller,
            &settings.memory_priority,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            observations.foreground_process_id(),
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_memory_trim_update(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
    ) -> MemoryTrimSnapshot {
        self.memory_trim_manager.update(
            &mut self.memory_trim_controller,
            settings,
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn run_memory_trim_now(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
    ) -> MemoryTrimSnapshot {
        self.memory_trim_manager.trim_now(
            &mut self.memory_trim_controller,
            settings,
            observations,
            &mut self.action_log,
        )
    }

    fn run_process_memory_trim(
        &mut self,
        target: &ProcessActionTarget,
        settings: &Settings,
    ) -> Result<(), String> {
        use crate::control::memory_trim::MemoryTrimOutcome;
        use crate::memory_units::capacity_label;

        let result = self.memory_trim_controller.trim(
            &ProcessControlTarget::from_action_target(target)
                .with_process_guard(&settings.advanced.process_guard),
            settings.general.allow_cross_session_process_control,
            1,
        );
        let (outcome, reason) = match &result {
            Ok(MemoryTrimOutcome::Trimmed {
                working_set_reduction_bytes: Some(bytes),
            }) => (
                ActionLogResult::Applied,
                t!(
                    "memory_trim.manual_reduction",
                    reduction = capacity_label(*bytes)
                )
                .into_owned(),
            ),
            Ok(MemoryTrimOutcome::Trimmed {
                working_set_reduction_bytes: None,
            }) => (
                ActionLogResult::Applied,
                t!("memory_trim.manual_reduction_unavailable").into_owned(),
            ),
            Ok(MemoryTrimOutcome::BelowMinimumWorkingSet) => (
                ActionLogResult::Skipped,
                t!("memory_trim.manual_no_trim").into_owned(),
            ),
            Err(error) => (ActionLogResult::Failed, error.to_string()),
        };
        self.action_log.record(
            ActionLogFeature::MemoryTrim,
            Some(target.id),
            &target.name,
            outcome,
            reason,
        );
        result.map(|_| ()).map_err(|error| error.to_string())
    }

    pub(super) fn run_sleep_prevention_update(
        &mut self,
        settings: &Settings,
        observations: &mut CycleObservations,
        windows_event_watcher_active: bool,
    ) -> SleepPreventionSnapshot {
        let suspended_instances: Vec<_> = if self.app_suspension_manager.has_tracked_suspensions() {
            match self.app_suspension_controller.lock() {
                Ok(controller) => self
                    .app_suspension_manager
                    .frozen_instances(&controller)
                    .collect(),
                Err(_) => {
                    return self.sleep_prevention_manager.unavailable(
                        &mut self.sleep_prevention_controller,
                        &mut self.action_log,
                        "Shared suspension state is unavailable.",
                    );
                }
            }
        } else {
            Vec::new()
        };
        self.sleep_prevention_manager.update(
            &mut self.sleep_prevention_controller,
            settings,
            SleepPreventionEnvironment {
                windows_event_watcher_active,
                suspended_instances: &suspended_instances,
            },
            observations,
            &mut self.action_log,
        )
    }

    pub(super) fn release_sleep_prevention(&mut self) -> SleepPreventionSnapshot {
        self.sleep_prevention_manager
            .reset(&mut self.sleep_prevention_controller, &mut self.action_log)
    }

    pub(super) fn timer_resolution_request_active(&self) -> bool {
        self.timer_resolution_controller
            .active_request_100ns()
            .is_some()
    }

    pub(super) fn run_timer_resolution_update(
        &mut self,
        settings: &Settings,
        waiting_for_power_source: bool,
        observations: &mut CycleObservations,
    ) -> TimerResolutionSnapshot {
        if waiting_for_power_source {
            return self.timer_resolution_manager.pause_for_power_source(
                &mut self.timer_resolution_controller,
                &mut self.action_log,
            );
        }
        let foreground_process =
            feature_refresh_required(settings, timer_resolution_required(settings))
                .then(|| observations.noncritical_foreground_process())
                .flatten();
        self.timer_resolution_manager.update(
            &mut self.timer_resolution_controller,
            &settings.timer_resolution,
            &settings.advanced.process_guard,
            settings.general.enabled,
            foreground_process
                .as_ref()
                .and_then(|process| process.executable_path.to_str()),
            &mut self.action_log,
        )
    }

    pub(super) fn run_check(
        &mut self,
        configured_settings: &Arc<Settings>,
        plugged_in: Option<bool>,
        wall_time: Option<&ByTimeClock>,
        activity_state: ActivityState,
        observations: &mut CycleObservations,
    ) -> Result<(), ActivePlanCheckError> {
        if self.power_plan_controller.adaptive_active() {
            self.power_plan_rule_context = None;
            self.by_cpu_load_scheduler.reset();
            return Ok(());
        }

        let active_plan = self
            .power_plan_controller
            .refresh_active_plan_for_status(Instant::now(), false);
        if ordinary_power_plan_waits_for_source(configured_settings, plugged_in) {
            return active_plan;
        }

        let settings = active_power_source_settings(configured_settings, plugged_in);
        let by_time_unavailable = wall_time.is_none() && by_time_rules_required(settings);
        let by_time_decision =
            wall_time.and_then(|clock| current_by_time_decision(&settings.by_time, clock.local()));
        if let Err(error) = active_plan {
            self.by_cpu_load_scheduler.reset();
            let status = self.power_plan_controller.status();
            let activity_conflicts_with_choice = matches!(
                (status.decision_state, activity_state),
                (Some(DecisionState::ByActivityIdle), ActivityState::Active)
                    | (Some(DecisionState::ByActivityActive), ActivityState::Idle)
            );
            let schedule_conflicts_with_choice = status.decision_state
                == Some(DecisionState::ByTime)
                && !by_time_unavailable
                && !by_time_decision.as_ref().is_some_and(|decision| {
                    status.rule_index == Some(decision.rule_index)
                        && status.target_guid.as_deref().is_some_and(|target| {
                            target.eq_ignore_ascii_case(&decision.power_plan_guid)
                        })
                });
            if self
                .power_plan_rule_context
                .as_ref()
                .is_some_and(|context| {
                    let focus_conflicts_with_choice = status.decision_state
                        == Some(DecisionState::ByFocus)
                        && observations
                            .cached_foreground_executable_path()
                            .is_some_and(|path| {
                                !settings.by_focus.enabled
                                    || !matching_by_focus_rules(
                                        &settings.by_focus,
                                        &settings.advanced.process_guard,
                                        path,
                                    )
                                    .next()
                                    .is_some_and(
                                        |(index, _, plan)| {
                                            status.rule_index == Some(index)
                                                && status.target_guid.as_deref().is_some_and(
                                                    |target| target.eq_ignore_ascii_case(plan),
                                                )
                                        },
                                    )
                            });
                    activity_conflicts_with_choice
                        || focus_conflicts_with_choice
                        || schedule_conflicts_with_choice
                        || (status.decision_state == Some(DecisionState::ByRunningApp)
                            && status.rule_index.is_some_and(|index| {
                                self.by_running_app_manager.rules_out_selection(index)
                            }))
                        || (!Arc::ptr_eq(&context.settings, configured_settings)
                            && !ordinary_power_plan_choice_matches(
                                &status,
                                active_power_source_settings(&context.settings, plugged_in),
                                settings,
                            ))
                })
            {
                self.power_plan_rule_context = None;
            }
            if let Some(feature) = status
                .decision_state
                .and_then(power_plan_action_log_feature)
            {
                self.action_log.record(
                    feature,
                    None,
                    String::new(),
                    ActionLogResult::Failed,
                    format!("Refreshing the active power plan failed: {error}"),
                );
            }
            return Err(error);
        }
        self.by_cpu_load_scheduler
            .observe_active_plan(self.power_plan_controller.current_guid());

        let cpu_sample = if by_cpu_load_sample_required(settings, plugged_in) {
            self.refresh_cpu_usage();
            self.cpu_usage
                .percent
                .zip(self.cpu_usage_sampled_at)
                .filter(|(usage, _)| usage.is_finite() && (0.0..=100.0).contains(usage))
        } else {
            None
        };
        let observe_foreground = ordinary_power_plan_stop(settings, plugged_in).is_none()
            && (foreground_lookup_required(settings)
                || self.power_plan_controller.has_focus_plan());
        let foreground_process_id = observe_foreground
            .then(|| observations.foreground_process_id())
            .flatten();
        let (foreground_executable_path, focus_process_name) = observe_foreground
            .then(|| observations.noncritical_foreground_process())
            .flatten()
            .map(|process| (process.executable_path, process.name))
            .unzip();
        let by_cpu_load_decision = self.by_cpu_load_scheduler.current_decision_for_sample_at(
            &settings.by_cpu_load,
            cpu_sample,
            Instant::now(),
        );
        let primary_cpu_load_rule_index = by_cpu_load_decision
            .as_ref()
            .filter(|decision| !decision.is_else())
            .map(|decision| decision.rule_index);
        let by_running_app = self.by_running_app_manager.active_decision().map(
            |(rule_index, rule_name, process_name, power_plan_guid)| ByRunningAppDecision {
                rule_index,
                rule_name,
                process_name,
                power_plan_guid,
            },
        );
        let running_process_name = by_running_app
            .as_ref()
            .map(|decision| decision.process_name.clone());
        let decision_input = DecisionInput {
            activity_state,
            foreground_executable_path,
            foreground_process_id,
            by_running_app_known: self.by_running_app_manager.observation_known(),
            cpu_load_known: cpu_sample.is_some(),
            plugged_in,
            by_running_app,
            by_time: by_time_decision,
            by_cpu_load: by_cpu_load_decision,
        };
        let decision = decide(settings, decision_input);
        if by_time_unavailable
            && decision.power_plan_guid.is_none()
            && !matches!(
                decision.state,
                DecisionState::Disabled | DecisionState::PausedWhilePluggedIn
            )
        {
            // Higher-priority matches still apply. Retain plan ownership until By Time can be observed.
            return Ok(());
        }
        self.power_plan_rule_context =
            decision
                .power_plan_guid
                .as_ref()
                .map(|_| PowerPlanRuleContext {
                    settings: Arc::clone(configured_settings),
                    source: active_power_source(plugged_in),
                });
        let result = self
            .power_plan_controller
            .reconcile_ordinary(decision, Instant::now());
        let status = self.power_plan_controller.status();
        let action_process_name = match (status.decision_state, status.rule_index) {
            (Some(DecisionState::ByFocus), Some(_)) => focus_process_name,
            (Some(DecisionState::ByRunningApp), Some(_)) => running_process_name,
            _ => None,
        }
        .unwrap_or_default();
        let feature = status
            .decision_state
            .and_then(power_plan_action_log_feature);
        let target_guid = status.target_guid.unwrap_or_default();
        let reason = status.reason.unwrap_or_default();
        match result {
            Ok(applied) => {
                let selected_cpu_load_rule_index = primary_cpu_load_rule_index.filter(|index| {
                    status.decision_state == Some(DecisionState::ByCpuLoad)
                        && status.rule_index == Some(*index)
                });
                self.by_cpu_load_scheduler.confirm_applied_rule(
                    selected_cpu_load_rule_index,
                    status.current_guid.as_deref(),
                    Instant::now(),
                );
                if let (true, Some(feature)) = (applied, feature) {
                    self.action_log.record(
                        feature,
                        None,
                        action_process_name,
                        ActionLogResult::Applied,
                        format!("{reason} Applied power plan {target_guid}."),
                    );
                }
                Ok(())
            }
            Err(error) => {
                self.by_cpu_load_scheduler
                    .confirm_applied_rule(None, None, Instant::now());
                if let Some(feature) = feature {
                    self.action_log.record(
                        feature,
                        None,
                        action_process_name,
                        ActionLogResult::Failed,
                        format!("{reason} Power plan switch failed: {error}"),
                    );
                }
                Err(ActivePlanCheckError::Operation(error))
            }
        }
    }

    fn switch_power_plan(
        &mut self,
        settings: &Settings,
        guid: &str,
    ) -> Result<(), RuntimeCommandError> {
        let plans = crate::power::list_plans().map_err(RuntimeCommandError::CommandFailed)?;
        let Some(plan) = plans
            .into_iter()
            .find(|plan| plan.guid.eq_ignore_ascii_case(guid))
        else {
            return Err(RuntimeCommandError::PowerPlanUnavailable);
        };
        if plan.managed_adaptive {
            return Err(ManualPowerPlanError::ManagedTarget.into());
        }
        let now = Instant::now();
        // Finish Adaptive Processor Power cleanup when the current policy allows it.
        let adaptive_active = settings.general.enabled && adaptive_power_plan_required(settings);
        if !(adaptive_active || self.adaptive_power_plan_waiting_for_source())
            && self.power_plan_controller.has_pending_cleanup()
        {
            self.power_plan_controller
                .release_adaptive(now)
                .map_err(ManualPowerPlanError::SwitchFailed)?;
        }
        let result = self.power_plan_controller.switch_manual(&plan.guid, now);
        if matches!(
            result,
            Ok(true) | Err(ManualPowerPlanError::ActiveRecoveryPending(_))
        ) {
            self.by_cpu_load_scheduler
                .observe_active_plan(Some(&plan.guid));
        }
        result.map(|_| ()).map_err(Into::into)
    }

    pub(super) fn refresh_active_plan(&mut self, force: bool) -> Result<(), ActivePlanCheckError> {
        self.power_plan_controller
            .refresh_active_plan_for_status(Instant::now(), force)
    }

    pub(super) fn refresh_cpu_usage(&mut self) {
        if self.cpu_usage_sampled_at.is_none_or(|sampled_at| {
            Instant::now().saturating_duration_since(sampled_at) >= CPU_USAGE_REFRESH_INTERVAL
        }) {
            let sample = self.cpu_monitor.sample_usage();
            self.record_cpu_usage(sample, Instant::now());
        }
    }

    fn record_cpu_usage(&mut self, sample: CpuUsageSnapshot, sampled_at: Instant) {
        if !sample
            .percent
            .is_some_and(|usage| usage.is_finite() && (0.0..=100.0).contains(&usage))
        {
            self.by_cpu_load_scheduler.reset();
        }
        self.cpu_usage = sample;
        self.cpu_usage_sampled_at = Some(sampled_at);
    }

    pub(super) fn power_plan_status(&mut self) -> (PowerPlanStatus, Option<&PowerPlanRuleContext>) {
        let adaptive_waits_for_source = self.adaptive_power_plan_waiting_for_source();
        // Cleanup can complete between Adaptive Processor Power updates.
        if self.adaptive_processor_power_error.is_some()
            && !self.power_plan_controller.has_pending_cleanup()
            && (adaptive_waits_for_source
                || self.last_settings.as_ref().is_some_and(|observed| {
                    let settings = observed.effective();
                    !feature_refresh_required(settings, adaptive_power_plan_required(settings))
                }))
        {
            self.adaptive_processor_power_error = None;
        }
        let mut status = self.power_plan_controller.status();
        status.adaptive_processor_power_error = self.adaptive_processor_power_error.clone();
        status.adaptive_processor_power_waiting_for_source = adaptive_waits_for_source;
        let stop_state = self.last_settings.as_ref().and_then(|settings| {
            ordinary_power_plan_stop(settings.effective(), settings.plugged_in)
                .map(|(state, _)| state)
        });
        let waits_for_source = self.last_settings.as_ref().is_some_and(|settings| {
            ordinary_power_plan_waits_for_source(&settings.configured, settings.plugged_in)
        });
        if status.owner == Some(PowerPlanOwner::AdaptiveProcessorPower)
            || (!waits_for_source
                && (status.owner != Some(PowerPlanOwner::OrdinaryAutomation)
                    || (status.restoring_previous
                        && (stop_state.is_none() || self.has_temporary_power_plan()))))
        {
            self.power_plan_rule_context = None;
            return (status, None);
        }
        if waits_for_source {
            self.power_plan_rule_context = None;
        }
        let context = self.power_plan_rule_context.as_ref();
        if let Some(decision_state) = waits_for_source
            .then_some(DecisionState::WaitingForObservation)
            .or(stop_state)
            .or_else(|| {
                context
                    .is_none()
                    .then_some(DecisionState::WaitingForObservation)
            })
        {
            // This is a display projection. The controller still owns any pending restoration.
            return (
                PowerPlanStatus {
                    active_plan_read_error: status.active_plan_read_error,
                    adaptive_processor_power_error: status.adaptive_processor_power_error,
                    adaptive_processor_power_waiting_for_source: adaptive_waits_for_source,
                    current_guid: status.current_guid,
                    decision_state: Some(decision_state),
                    ..Default::default()
                },
                None,
            );
        }
        let rule_context = context.filter(|_| status.rule_index.is_some());
        (status, rule_context)
    }

    pub(super) fn clear_ordinary_power_plan_decision(&mut self) {
        self.power_plan_controller.clear_ordinary_decision();
    }
}

fn adaptive_power_launch_eligible(
    process: &ProcessInfo,
    creation: u64,
    process_guard: &ProcessGuardSettings,
) -> bool {
    let self_id = std::process::id();
    let Some(session) = process_session_id(self_id) else {
        return false;
    };
    focus_process_priority_eligible(process_guard, process.id, &process.name, self_id, session)
        && focus_and_launch_profile_eligible(process.id, creation)
}

fn ordinary_power_plan_choice_matches(
    status: &PowerPlanStatus,
    previous: &Settings,
    current: &Settings,
) -> bool {
    let previous_activity = &previous.by_activity;
    let activity = &current.by_activity;
    let same_target = match status.decision_state {
        Some(DecisionState::ByActivityIdle) => {
            activity.power_plans.power_save_guid == previous_activity.power_plans.power_save_guid
        }
        Some(DecisionState::ByActivityActive) => {
            activity.switch_to_performance_on_resume
                && activity.power_plans.performance_guid
                    == previous_activity.power_plans.performance_guid
        }
        _ => return indexed_power_plan_rule_matches(status, previous, current),
    };
    same_target
        && activity.enabled
        && activity.idle_timeout_seconds == previous_activity.idle_timeout_seconds
        && activity.input_detection == previous_activity.input_detection
}

fn indexed_power_plan_rule_matches(
    status: &PowerPlanStatus,
    previous: &Settings,
    current: &Settings,
) -> bool {
    let Some(index) = status.rule_index else {
        return false;
    };
    macro_rules! same_rule {
        ($feature:ident) => {
            current.$feature.enabled
                && current
                    .$feature
                    .rules
                    .get(index)
                    .is_some_and(|rule| previous.$feature.rules.get(index) == Some(rule))
        };
    }
    match status.decision_state {
        Some(DecisionState::ByFocus) => {
            same_rule!(by_focus)
                && !current.advanced.process_guard.changed_for_selector(
                    &previous.advanced.process_guard,
                    &current.by_focus.rules[index].selector,
                )
        }
        Some(DecisionState::ByRunningApp) => {
            same_rule!(by_running_app)
                && !current.advanced.process_guard.changed_for_selector(
                    &previous.advanced.process_guard,
                    &current.by_running_app.rules[index].selector,
                )
        }
        Some(DecisionState::ByCpuLoad) => same_rule!(by_cpu_load),
        Some(DecisionState::ByTime) => same_rule!(by_time),
        _ => false,
    }
}

pub(super) fn power_plan_action_log_feature(state: DecisionState) -> Option<ActionLogFeature> {
    match state {
        DecisionState::ByFocus => Some(ActionLogFeature::ByFocus),
        DecisionState::ByRunningApp => Some(ActionLogFeature::ByRunningApp),
        DecisionState::ByTime => Some(ActionLogFeature::ByTime),
        DecisionState::ByCpuLoad => Some(ActionLogFeature::ByCpuLoad),
        DecisionState::ByActivityIdle | DecisionState::ByActivityActive => {
            Some(ActionLogFeature::ByActivity)
        }
        DecisionState::Disabled
        | DecisionState::PausedWhilePluggedIn
        | DecisionState::WaitingForObservation
        | DecisionState::NoPowerPlanSelected => None,
    }
}

fn record_adaptive_power_releases(
    action_log: &mut ActionLog,
    summary: PriorityEfficiencyReleaseSummary,
) {
    if summary.restored_processes > 0 {
        action_log.record(
            ActionLogFeature::AdaptiveEngine,
            None,
            "",
            ActionLogResult::Restored,
            format!(
                "Restored energy-efficient scheduling for {}.",
                process_count_label(summary.restored_processes)
            ),
        );
    }
    for failure in summary.failures {
        action_log.record(
            ActionLogFeature::AdaptiveEngine,
            Some(failure.process_id),
            failure.process_name,
            ActionLogResult::Failed,
            format!(
                "Could not restore energy-efficient scheduling: {}",
                failure.error
            ),
        );
    }
}

fn record_adaptive_io_releases(action_log: &mut ActionLog, summary: IoPriorityReleaseSummary) {
    if summary.restored_processes > 0 {
        action_log.record(
            ActionLogFeature::AdaptiveEngine,
            None,
            "",
            ActionLogResult::Restored,
            format!(
                "Restored I/O priority for {}.",
                process_count_label(summary.restored_processes)
            ),
        );
    }
    for failure in summary.failures {
        action_log.record(
            ActionLogFeature::AdaptiveEngine,
            Some(failure.process_id),
            failure.process_name,
            ActionLogResult::Failed,
            format!("Could not restore I/O priority: {}", failure.error),
        );
    }
}

fn collect_restore_error(errors: &mut Vec<String>, feature: &str, error: Option<String>) {
    if let Some(error) = error {
        errors.push(format!("restore {feature}: {error}"));
    }
}

pub(super) fn processor_affinity_hard_settings(settings: &Settings) -> CpuAllocationSettings {
    let mut processor_affinity_hard = settings.processor_affinity_hard.clone();
    processor_affinity_hard.rules.retain(|rule| {
        !cpu_allocation::hard_target_reserved_by_soft(&settings.cpu_sets_soft.rules, &rule.selector)
    });
    processor_affinity_hard
}

pub(super) fn explicit_cpu_allocation_rules<'a>(
    settings: &'a Settings,
    alternate: Option<&'a Settings>,
) -> Vec<&'a [crate::config::CpuAllocationRule]> {
    std::iter::once(settings)
        .chain(alternate)
        .flat_map(|profile| [&profile.cpu_sets_soft, &profile.processor_affinity_hard])
        .filter(|feature| feature.enabled)
        .filter(|feature| {
            feature
                .rules
                .iter()
                .any(cpu_allocation::cpu_allocation_rule_is_active)
        })
        .map(|feature| feature.rules.as_slice())
        .collect()
}

impl Drop for RuntimeCore {
    fn drop(&mut self) {
        let _ = self.shutdown();
        if let Some(shared) = self.action_log_session.take() {
            let mut state = shared.lock_state();
            let mut log = std::mem::take(&mut self.action_log);
            if std::mem::take(&mut state.action_log_clear_requested) {
                log.clear();
            } else if log.revision() != self.published_action_log_revision {
                update_action_log(&shared, &mut state, log.entries_snapshot(), log.summaries());
            }
            state.idle_action_log = Some(log);
        }
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn inactive_adaptive_power_clears_errors_after_the_managed_plan_is_released() {
        const CLEANUP_ERROR: &str = "Access is denied. (0x00000005)";
        const APPLY_ERROR: &str = "Adaptive plan apply failed";
        let profiles = |master, ac, battery| {
            let mut settings = Settings::default();
            settings.general.enabled = master;
            settings.adaptive_engine.adaptive_processor_power_enabled = ac;
            settings
                .battery_profile_mut()
                .adaptive_engine
                .adaptive_processor_power_enabled = battery;
            Arc::new(settings)
        };
        for (plugged_in, master, ac, battery) in [
            (Some(true), true, false, true),
            (Some(false), true, true, false),
            (Some(false), false, true, true),
            (None, true, false, true),
        ] {
            let mut runner = RuntimeCore::default();
            runner.shutdown_started = true;
            runner.last_settings = Some(ObservedSettings {
                configured: profiles(master, ac, battery),
                plugged_in,
            });
            runner.power_plan_controller = PowerPlanController::temporary_adaptive_fixture();
            runner.adaptive_processor_power_error = Some(
                AdaptiveProcessorPowerError::CleanupRetry(CLEANUP_ERROR.into()),
            );
            assert_eq!(
                runner.power_plan_status().0.adaptive_processor_power_error,
                Some(AdaptiveProcessorPowerError::CleanupRetry(
                    CLEANUP_ERROR.into()
                ))
            );

            runner.power_plan_controller = PowerPlanController::default();
            assert!(runner
                .power_plan_status()
                .0
                .adaptive_processor_power_error
                .is_none());
            runner.last_settings = Some(ObservedSettings {
                configured: profiles(true, true, true),
                plugged_in,
            });
            assert!(runner
                .power_plan_status()
                .0
                .adaptive_processor_power_error
                .is_none());

            runner.adaptive_processor_power_error =
                Some(AdaptiveProcessorPowerError::Operation(APPLY_ERROR.into()));
            assert_eq!(
                runner.power_plan_status().0.adaptive_processor_power_error,
                Some(AdaptiveProcessorPowerError::Operation(APPLY_ERROR.into()))
            );
        }
    }

    #[test]
    fn power_only_samples_foreground_demand_and_reprimes_on_power_source_change() {
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        let mut settings = Settings::default();
        settings.adaptive_engine.adaptive_processor_power_enabled = true;
        let _ = settings.battery_profile_mut();
        let settings = Arc::new(settings);
        assert!(!adaptive_engine_process_required(&settings));
        assert!(adaptive_power_plan_required(&settings));
        assert!(runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true)));

        let id = u32::MAX;
        let start = Instant::now();
        let sample = |second, generation, cpu_time_100ns: Option<u64>| {
            CycleObservations::with_adaptive_cpu_sample(
                vec![ProcessInfo {
                    id,
                    name: "csrss.exe".into(),
                    creation_time: Some(generation),
                    parent_id: None,
                    session_id: None,
                    user_name: None,
                    is_service_account: None,
                    is_critical: None,
                    can_set_information: false,
                    image_path: None,
                }],
                Some(id),
                cpu_time_100ns.map(|cpu_time_100ns| crate::cpu::ProcessCpuSample {
                    cpu_time_100ns,
                    sampled_at: start + Duration::from_secs(second),
                }),
            )
        };
        let work = 1_000_000_000_000;
        assert_eq!(
            runner
                .sample_adaptive_power_foreground(&Default::default(), &mut sample(0, 1, Some(0))),
            (true, None)
        );
        assert_eq!(
            runner.sample_adaptive_power_foreground(
                &Default::default(),
                &mut sample(1, 1, Some(work))
            ),
            (false, Some(100.0))
        );
        assert!(runner.note_settings(&settings, AutomationWakeEvents::default(), Some(false)));
        assert_eq!(
            runner.sample_adaptive_power_foreground(
                &Default::default(),
                &mut sample(2, 1, Some(work * 2))
            ),
            (false, None)
        );
        assert_eq!(
            runner.sample_adaptive_power_foreground(
                &Default::default(),
                &mut sample(3, 1, Some(work * 3))
            ),
            (false, Some(100.0))
        );
        for (second, generation, counter, expected) in [
            (4, 1, None, (false, None)),
            (5, 1, Some(work * 5), (false, None)),
            (6, 2, Some(0), (true, None)),
        ] {
            assert_eq!(
                runner.sample_adaptive_power_foreground(
                    &Default::default(),
                    &mut sample(second, generation, counter)
                ),
                expected
            );
        }
        let mut missing_root = CycleObservations::with_adaptive_cpu_sample(vec![], Some(id), None);
        assert_eq!(
            runner.sample_adaptive_power_foreground(&Default::default(), &mut missing_root),
            (false, None)
        );
        assert_eq!(
            runner.sample_adaptive_power_foreground(
                &Default::default(),
                &mut sample(7, 2, Some(work))
            ),
            (false, None)
        );
    }

    #[test]
    fn equal_settings_replacement_updates_identity_without_invalidation() {
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        let settings = Arc::new(Settings::default());
        let replacement = Arc::new(settings.as_ref().clone());
        let events = AutomationWakeEvents::default();
        assert!(runner.note_settings(&settings, events, Some(true)));
        assert!(!runner.note_settings(&replacement, events, Some(true)));
        assert!(runner
            .last_settings
            .as_ref()
            .is_some_and(|observed| Arc::ptr_eq(&observed.configured, &replacement)));
    }

    #[test]
    fn coalesced_settings_cancel_restoration_even_while_adaptive_checks_are_paused() {
        let mut runner = RuntimeCore::default();
        // The fixture contains synthetic plan IDs and must never run native shutdown.
        runner.shutdown_started = true;
        runner.power_plan_controller = PowerPlanController::temporary_adaptive_fixture();
        let mut settings = Arc::new(Settings::default());
        Arc::make_mut(&mut settings)
            .general
            .restore_previous_power_plan = true;
        assert!(!automation_worker_required(&settings));
        let mut revision = SettingsRevision::initial();
        let runtime = RuntimeHandle::start(&RuntimeSettingsSnapshot {
            value: Arc::clone(&settings),
            runtime_revision: revision,
            persisted_revision: revision,
        });
        let mut save = |value| {
            revision = revision.next();
            runtime.replace_settings(&RuntimeSettingsSnapshot {
                value,
                runtime_revision: revision,
                persisted_revision: revision,
            });
        };
        let mut edited = Arc::clone(&settings);
        Arc::make_mut(&mut edited).general.check_interval_ms += 100;
        save(edited);
        save(Arc::clone(&settings));
        let snapshot = automation_snapshot(&runtime.shared).unwrap();
        runner.note_settings(&snapshot.settings, snapshot.wake_events, Some(true));
        assert!(runner.has_temporary_power_plan());

        let mut disabled = Arc::clone(&settings);
        Arc::make_mut(&mut disabled)
            .general
            .restore_previous_power_plan = false;
        save(disabled);
        save(Arc::clone(&settings));
        let snapshot = automation_snapshot(&runtime.shared).unwrap();
        assert!(snapshot.settings.general.restore_previous_power_plan);
        runner.note_settings(&snapshot.settings, snapshot.wake_events, Some(true));
        assert!(!runner.has_temporary_power_plan());
        assert!(
            !automation_snapshot(&runtime.shared)
                .unwrap()
                .wake_events
                .restore_previous_plan_disabled
        );

        runner.power_plan_rule_context = Some(PowerPlanRuleContext {
            settings: Arc::clone(&settings),
            source: PowerSourceProfile::PluggedIn,
        });
        assert!(runner
            .run_check(
                &settings,
                Some(true),
                None,
                ActivityState::Unknown,
                &mut CycleObservations::default(),
            )
            .is_ok());
        assert!(runner.power_plan_rule_context.is_none());
        assert!(!runner.has_temporary_power_plan());
        assert!(runner.power_plan_controller.adaptive_active());
        assert!(runner.cpu_usage_sampled_at.is_none());
        runner.power_plan_controller = PowerPlanController::default();
    }

    #[test]
    fn unavailable_by_time_clock_keeps_the_last_power_plan_rule_context() {
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        let mut settings = Settings::default();
        settings.by_time.enabled = true;
        settings.by_time.rules[0].power_plan_guid = Some("fixture-scheduled-plan".into());
        let settings = Arc::new(settings);
        runner.power_plan_rule_context = Some(PowerPlanRuleContext {
            settings: Arc::clone(&settings),
            source: PowerSourceProfile::PluggedIn,
        });
        runner
            .run_check(
                &settings,
                Some(true),
                None,
                ActivityState::Unknown,
                &mut CycleObservations::default(),
            )
            .unwrap();
        assert!(runner.power_plan_rule_context.is_some());
    }

    #[test]
    fn power_plan_rule_context_tracks_logical_source_and_decision_release() {
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        let settings = Arc::new(Settings::default());
        for plugged_in in [None, Some(false)] {
            runner.power_plan_rule_context = Some(PowerPlanRuleContext {
                settings: Arc::clone(&settings),
                source: PowerSourceProfile::PluggedIn,
            });
            runner.note_settings(&settings, AutomationWakeEvents::default(), plugged_in);
            assert_eq!(
                runner.power_plan_rule_context.is_some(),
                plugged_in.is_none()
            );
        }
        runner.power_plan_rule_context = Some(PowerPlanRuleContext {
            settings,
            source: PowerSourceProfile::OnBattery,
        });
        let (_, context) = runner.power_plan_status();
        assert!(context.is_none());
        assert!(runner.power_plan_rule_context.is_none());
    }

    #[test]
    fn battery_only_power_plan_rules_wait_for_a_verified_source() {
        let mut settings = Settings::default();
        let battery = settings.battery_profile_mut();
        battery.by_time.enabled = true;
        battery.by_time.rules.push(crate::config::ByTimeRule {
            enabled: true,
            days: vec![crate::config::WeekdaySetting::Mon],
            power_plan_guid: Some("battery-plan".into()),
            ..Default::default()
        });
        let settings = Arc::new(settings);
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        runner.note_settings(&settings, AutomationWakeEvents::default(), None);
        runner.power_plan_rule_context = Some(PowerPlanRuleContext {
            settings: Arc::clone(&settings),
            source: PowerSourceProfile::PluggedIn,
        });

        assert!(!power_plan_checks_required(&settings));
        assert!(ordinary_power_plan_waits_for_source(&settings, None));
        let (status, context) = runner.power_plan_status();
        assert_eq!(
            status.decision_state,
            Some(DecisionState::WaitingForObservation)
        );
        assert!(context.is_none());
        assert!(runner.power_plan_rule_context.is_none());
        for plugged_in in [Some(false), Some(true)] {
            assert!(!ordinary_power_plan_waits_for_source(&settings, plugged_in));
        }
    }

    #[test]
    fn saved_power_plan_rules_preserve_only_the_matching_index() {
        let mut previous = Settings::default();
        previous.by_time.enabled = true;
        previous.by_time.rules.push(crate::config::ByTimeRule {
            power_plan_guid: Some("original".to_owned()),
            ..Default::default()
        });
        let status = PowerPlanStatus {
            decision_state: Some(DecisionState::ByTime),
            rule_index: Some(1),
            ..Default::default()
        };
        let mut current = previous.clone();
        current.by_time.rules[0].enabled = false;
        assert!(indexed_power_plan_rule_matches(
            &status, &previous, &current
        ));
        current.by_time.rules[1].power_plan_guid = Some("replacement".to_owned());
        assert!(!indexed_power_plan_rule_matches(
            &status, &previous, &current
        ));
        current.by_time.rules = previous.by_time.rules.clone();
        current.by_time.rules.swap(0, 1);
        assert!(!indexed_power_plan_rule_matches(
            &status, &previous, &current
        ));
    }

    #[test]
    fn saved_activity_plan_depends_on_the_selected_slot_and_input_policy() {
        let mut previous = Settings::default();
        previous.by_activity.enabled = true;
        previous.by_activity.power_plans.performance_guid = Some("active".to_owned());
        let status = PowerPlanStatus {
            decision_state: Some(DecisionState::ByActivityActive),
            ..Default::default()
        };
        let mut current = previous.clone();
        current.by_activity.power_plans.power_save_guid = Some("idle".to_owned());
        assert!(ordinary_power_plan_choice_matches(
            &status, &previous, &current
        ));
        current.by_activity.idle_timeout_seconds += 1;
        assert!(!ordinary_power_plan_choice_matches(
            &status, &previous, &current
        ));
    }

    #[test]
    fn cpu_load_source_boundaries_discard_cached_usage_before_zero_duration_rules() {
        use crate::config::{ByCpuLoadRule, CpuLoadPercent, CpuUsageComparison};

        let mut settings = Settings::default();
        settings.by_cpu_load.enabled = true;
        settings.by_cpu_load.rules = vec![ByCpuLoadRule {
            comparison: CpuUsageComparison::AtOrAbove,
            threshold_percent: CpuLoadPercent::new(75).unwrap(),
            duration_seconds: 0,
            power_plan_guid: Some("target".into()),
            ..Default::default()
        }];
        let settings = Arc::new(settings);
        let mut power_changed = AutomationWakeEvents::default();
        power_changed.insert_windows_event(WindowsAutomationEvent::PowerChanged);
        let mut suspend_resume = AutomationWakeEvents::default();
        suspend_resume.insert_windows_event(WindowsAutomationEvent::SuspendResume);
        let settings_changed = AutomationWakeEvents {
            settings_changed: true,
            ..Default::default()
        };
        for (previous_source, next_source, events, discard) in [
            (Some(true), Some(false), power_changed, true),
            (Some(false), Some(true), power_changed, true),
            (Some(true), None, power_changed, true),
            (None, Some(true), power_changed, true),
            (Some(true), Some(true), suspend_resume, true),
            (Some(true), Some(true), power_changed, false),
            (Some(true), Some(true), settings_changed, false),
        ] {
            let mut runner = RuntimeCore::default();
            runner.note_settings(&settings, AutomationWakeEvents::default(), previous_source);
            let start = Instant::now();
            runner.cpu_usage.percent = Some(80.0);
            runner.cpu_usage_sampled_at = Some(start);

            runner.note_settings(&settings, events, next_source);
            let decision = runner.by_cpu_load_scheduler.current_decision_at(
                &settings.by_cpu_load,
                runner.cpu_usage.percent,
                start,
            );
            assert_eq!(decision.is_none(), discard);
            assert_eq!(runner.cpu_usage_sampled_at, (!discard).then_some(start));
        }
    }

    #[test]
    fn power_plan_notifications_preserve_cpu_load_qualification_and_holds() {
        use crate::config::{
            ByCpuLoadRule, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison,
        };

        for stability in [
            None,
            Some(ByCpuLoadStability {
                exit_threshold_percent: CpuLoadPercent::new(65).unwrap(),
                exit_upper_threshold_percent: None,
                minimum_hold_seconds: 30,
            }),
        ] {
            let mut settings = Settings::default();
            settings.by_cpu_load.enabled = true;
            settings.by_cpu_load.rules = vec![ByCpuLoadRule {
                comparison: CpuUsageComparison::AtOrAbove,
                threshold_percent: CpuLoadPercent::new(75).unwrap(),
                duration_seconds: 2,
                stability: stability.clone(),
                power_plan_guid: Some("target".into()),
                else_enabled: true,
                else_power_plan_guid: Some("return".into()),
                ..Default::default()
            }];
            let settings = Arc::new(settings);
            let mut runner = RuntimeCore::default();
            runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
            let start = Instant::now();
            assert!(runner
                .by_cpu_load_scheduler
                .current_decision_at(&settings.by_cpu_load, Some(80.0), start)
                .unwrap()
                .is_else());
            let decision = runner
                .by_cpu_load_scheduler
                .current_decision_at(
                    &settings.by_cpu_load,
                    Some(80.0),
                    start + Duration::from_secs(2),
                )
                .unwrap();
            assert!(!decision.is_else());
            runner.by_cpu_load_scheduler.confirm_applied_rule(
                Some(decision.rule_index),
                Some("target"),
                start + Duration::from_secs(2),
            );

            let mut events = AutomationWakeEvents::default();
            events.insert_windows_event(WindowsAutomationEvent::PowerChanged);
            assert!(!runner.note_settings(&settings, events, Some(true)));
            assert!(!runner
                .by_cpu_load_scheduler
                .current_decision_at(
                    &settings.by_cpu_load,
                    Some(70.0),
                    start + Duration::from_secs(3),
                )
                .unwrap()
                .is_else());
            assert_eq!(
                runner
                    .by_cpu_load_scheduler
                    .current_decision_at(
                        &settings.by_cpu_load,
                        Some(20.0),
                        start + Duration::from_secs(4),
                    )
                    .unwrap()
                    .is_else(),
                stability.is_none()
            );
            assert!(runner
                .by_cpu_load_scheduler
                .current_decision_at(
                    &settings.by_cpu_load,
                    Some(20.0),
                    start + Duration::from_secs(32),
                )
                .unwrap()
                .is_else());
        }
    }

    #[test]
    fn source_transitions_and_suspend_resume_restart_cpu_load_qualification_and_holds() {
        use crate::config::{
            ByCpuLoadRule, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison,
        };

        for (previous_source, next_source, suspend_resume) in [
            (Some(true), Some(false), false),
            (Some(false), Some(true), false),
            (Some(true), None, false),
            (None, Some(true), false),
            (Some(true), Some(true), true),
        ] {
            for activated in [false, true] {
                let mut settings = Settings::default();
                settings.by_cpu_load.enabled = true;
                settings.by_cpu_load.rules = vec![ByCpuLoadRule {
                    comparison: CpuUsageComparison::AtOrAbove,
                    threshold_percent: CpuLoadPercent::new(75).unwrap(),
                    duration_seconds: 2,
                    stability: Some(ByCpuLoadStability {
                        exit_threshold_percent: CpuLoadPercent::new(65).unwrap(),
                        exit_upper_threshold_percent: None,
                        minimum_hold_seconds: 30,
                    }),
                    power_plan_guid: Some("target".into()),
                    ..Default::default()
                }];
                let settings = Arc::new(settings);
                let mut runner = RuntimeCore::default();
                runner.note_settings(&settings, AutomationWakeEvents::default(), previous_source);
                let start = Instant::now();
                assert!(runner
                    .by_cpu_load_scheduler
                    .current_decision_at(&settings.by_cpu_load, Some(80.0), start)
                    .is_none());
                if activated {
                    let decision = runner
                        .by_cpu_load_scheduler
                        .current_decision_at(
                            &settings.by_cpu_load,
                            Some(80.0),
                            start + Duration::from_secs(2),
                        )
                        .unwrap();
                    runner.by_cpu_load_scheduler.confirm_applied_rule(
                        Some(decision.rule_index),
                        Some("target"),
                        start + Duration::from_secs(2),
                    );
                }

                let mut events = AutomationWakeEvents::default();
                events.insert_windows_event(if suspend_resume {
                    WindowsAutomationEvent::SuspendResume
                } else {
                    WindowsAutomationEvent::PowerChanged
                });
                assert!(events.power_changed);
                assert_eq!(events.suspend_resume, suspend_resume);
                assert!(runner.note_settings(&settings, events, next_source));
                assert!(!runner.note_settings(
                    &settings,
                    AutomationWakeEvents::default(),
                    next_source,
                ));
                assert!(runner
                    .by_cpu_load_scheduler
                    .current_decision_at(
                        &settings.by_cpu_load,
                        Some(if activated { 70.0 } else { 80.0 }),
                        start + Duration::from_secs(3),
                    )
                    .is_none());
            }
        }
    }

    #[test]
    fn cpu_load_qualification_and_hold_restart_after_an_inactive_power_profile() {
        use crate::config::{
            ByCpuLoadRule, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison,
        };

        let mut settings = Settings::default();
        settings.by_activity.enabled = false;
        settings.by_time.enabled = false;
        settings.by_focus.enabled = false;
        settings.by_running_app.enabled = false;
        settings.by_cpu_load.enabled = true;
        settings.by_cpu_load.rules = vec![ByCpuLoadRule {
            enabled: true,
            name: "Sustained load".into(),
            comparison: CpuUsageComparison::AtOrAbove,
            threshold_percent: CpuLoadPercent::new(75).unwrap(),
            upper_threshold_percent: None,
            duration_seconds: 30,
            stability: Some(ByCpuLoadStability {
                exit_threshold_percent: CpuLoadPercent::new(65).unwrap(),
                exit_upper_threshold_percent: None,
                minimum_hold_seconds: 30,
            }),
            power_plan_guid: Some("high-load-plan".into()),
            else_enabled: false,
            else_power_plan_guid: None,
        }];
        settings.battery_profile_mut().by_cpu_load.enabled = false;
        assert!(automation_worker_required(&settings));
        assert!(!power_plan_checks_required(settings.battery_profile()));

        let settings = Arc::new(settings);
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
        assert!(runner
            .by_cpu_load_scheduler
            .current_decision_at(&settings.by_cpu_load, Some(80.0), start)
            .is_none());
        runner.note_settings(&settings, AutomationWakeEvents::default(), Some(false));
        // The idle Battery profile keeps the worker alive without calling the scheduler.
        runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
        assert!(runner
            .by_cpu_load_scheduler
            .current_decision_at(
                &settings.by_cpu_load,
                Some(80.0),
                start + Duration::from_secs(60),
            )
            .is_none());
        assert!(!runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true)));
        let decision = runner
            .by_cpu_load_scheduler
            .current_decision_at(
                &settings.by_cpu_load,
                Some(80.0),
                start + Duration::from_secs(90),
            )
            .unwrap();
        assert_eq!(decision.power_plan_guid, "high-load-plan");
        runner.by_cpu_load_scheduler.confirm_applied_rule(
            Some(decision.rule_index),
            Some("high-load-plan"),
            start + Duration::from_secs(90),
        );
        assert!(runner
            .by_cpu_load_scheduler
            .current_decision_at(
                &settings.by_cpu_load,
                Some(20.0),
                start + Duration::from_secs(91),
            )
            .is_some());
        runner.note_settings(&settings, AutomationWakeEvents::default(), Some(false));
        runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
        assert!(runner
            .by_cpu_load_scheduler
            .current_decision_at(
                &settings.by_cpu_load,
                Some(20.0),
                start + Duration::from_secs(92),
            )
            .is_none());
    }

    #[test]
    fn cpu_load_resumes_with_a_fresh_sample_only_after_all_consumers_yield() {
        for (plugged_in, paused, adaptive_enabled, processor_power_enabled) in [
            (Some(true), false, false, false),
            (Some(true), false, true, false),
            (Some(true), true, false, false),
            (Some(true), true, true, false),
            (Some(true), true, false, true),
            (None, true, false, false),
        ] {
            let mut runner = RuntimeCore::default();
            let mut settings = Settings::default();
            settings.general.enabled = true;
            settings.general.pause_power_plan_switching_while_plugged_in = paused;
            settings.adaptive_engine.enabled = adaptive_enabled;
            settings.adaptive_engine.adaptive_processor_power_enabled = processor_power_enabled;
            settings.by_cpu_load.rules = vec![crate::config::ByCpuLoadRule {
                power_plan_guid: Some("target".into()),
                ..Default::default()
            }];
            settings.by_cpu_load.enabled = paused;
            let mut settings = Arc::new(settings);
            runner.note_settings(&settings, AutomationWakeEvents::default(), plugged_in);

            let sampled_at = Instant::now();
            runner.cpu_usage.percent = Some(90.0);
            runner.cpu_usage_sampled_at = Some(sampled_at);

            let edited = Arc::make_mut(&mut settings);
            edited.by_cpu_load.enabled = true;
            edited.general.pause_power_plan_switching_while_plugged_in = false;
            runner.note_settings(&settings, AutomationWakeEvents::default(), plugged_in);
            let shared = adaptive_enabled || processor_power_enabled;
            assert_eq!(runner.cpu_usage.percent, shared.then_some(90.0));
            assert_eq!(runner.cpu_usage_sampled_at, shared.then_some(sampled_at));
        }
    }

    #[test]
    fn incidental_cpu_usage_gaps_reset_by_cpu_load_qualification() {
        use crate::config::{ByCpuLoadRule, CpuLoadPercent, CpuUsageComparison};

        let mut settings = Settings::default().by_cpu_load;
        settings.enabled = true;
        settings.rules = vec![ByCpuLoadRule {
            comparison: CpuUsageComparison::AtOrAbove,
            threshold_percent: CpuLoadPercent::new(75).unwrap(),
            duration_seconds: 8,
            power_plan_guid: Some("target".into()),
            ..Default::default()
        }];
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        let hot = CpuUsageSnapshot {
            percent: Some(85.0),
            ..Default::default()
        };
        let check = |runner: &mut RuntimeCore, now| {
            runner.by_cpu_load_scheduler.current_decision_for_sample_at(
                &settings,
                runner.cpu_usage.percent.zip(runner.cpu_usage_sampled_at),
                now,
            )
        };
        runner.record_cpu_usage(hot, start);
        assert!(check(&mut runner, start).is_none());
        runner.record_cpu_usage(CpuUsageSnapshot::default(), start + Duration::from_secs(5));
        let next_check = start + Duration::from_secs(10);
        runner.record_cpu_usage(hot, next_check);
        assert!(check(&mut runner, next_check).is_none());
    }

    #[test]
    fn explicit_settings_events_do_not_skip_bookkeeping() {
        for explicit in [false, true] {
            for changed in [false, true] {
                let mut runner = RuntimeCore::default();
                let mut settings = Settings::default();
                settings.advanced.action_log_mode = crate::config::ActionLogMode::Off;
                let mut settings = Arc::new(settings);
                runner.note_settings(&settings, AutomationWakeEvents::default(), Some(true));
                if changed {
                    let settings = Arc::make_mut(&mut settings);
                    settings.advanced.action_log_mode = crate::config::ActionLogMode::Full;
                    settings.general.enabled = !settings.general.enabled;
                }
                assert_eq!(
                    runner.note_settings(
                        &settings,
                        AutomationWakeEvents {
                            settings_changed: explicit,
                            ..Default::default()
                        },
                        Some(true),
                    ),
                    changed || explicit
                );
                assert_eq!(
                    runner
                        .last_settings
                        .as_ref()
                        .map(ObservedSettings::effective),
                    Some(settings.as_ref())
                );
                runner.action_log.record(
                    crate::action_log::ActionLogFeature::ThreadPriority,
                    None,
                    "",
                    crate::action_log::ActionLogResult::Applied,
                    "test",
                );
                assert_eq!(runner.action_log.entries().len(), usize::from(changed));
                assert!(!runner.note_settings(
                    &settings,
                    AutomationWakeEvents::default(),
                    Some(true),
                ));
            }
        }
    }

    #[test]
    fn activity_classification_and_deadline_use_only_selected_sources() {
        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        let mut settings = Settings::default();
        settings.by_activity.enabled = true;
        settings.by_activity.idle_timeout_seconds = 30;
        settings.by_activity.power_plans.power_save_guid = Some("idle".into());
        settings.by_activity.switch_to_performance_on_resume = false;
        assert_ne!(input_hook_config(&settings), InputHookConfig::default());

        for selected in 1..8 {
            settings.by_activity.input_detection.keyboard = selected & 1 != 0;
            settings.by_activity.input_detection.mouse = selected & 2 != 0;
            settings.by_activity.input_detection.controller = selected & 4 != 0;
            let mut runner = RuntimeCore::default();
            runner.input_activity.configure(
                InputHookConfig {
                    keyboard: true,
                    mouse: true,
                },
                start,
            );
            runner.controller_observed_since = Some(start);
            // Recent events from disabled sources must not postpone idle.
            runner.input_activity.record(
                InputHookEvents {
                    keyboard: selected & 1 == 0,
                    mouse: selected & 2 == 0,
                    ..Default::default()
                },
                now,
            );
            let snapshot = runner.activity_snapshot(&settings, now);
            assert_eq!(snapshot.state, crate::activity::ActivityState::Idle);
            assert_eq!(snapshot.idle_for, Some(Duration::from_secs(60)));
            assert_eq!(
                activity_idle_check_delay(&settings, snapshot.idle_for),
                None
            );

            if selected & 3 != 0 {
                runner.input_activity.record(
                    InputHookEvents {
                        keyboard: selected & 1 != 0,
                        mouse: selected & 2 != 0,
                        ..Default::default()
                    },
                    now - Duration::from_secs(5),
                );
                let snapshot = runner.activity_snapshot(&settings, now);
                assert_eq!(snapshot.state, crate::activity::ActivityState::Active);
                assert_eq!(snapshot.idle_for, Some(Duration::from_secs(5)));
                assert_eq!(
                    activity_idle_check_delay(&settings, snapshot.idle_for),
                    Some(Duration::from_secs(25))
                );
            }

            runner.input_activity.configure(
                InputHookConfig {
                    keyboard: true,
                    mouse: true,
                },
                now,
            );
            runner.controller_observed_since = Some(now);
            let snapshot = runner.activity_snapshot(&settings, now);
            assert_eq!(snapshot.state, crate::activity::ActivityState::Active);
            assert_eq!(
                activity_idle_check_delay(&settings, snapshot.idle_for),
                Some(Duration::from_secs(30))
            );
        }

        let runner = RuntimeCore::default();
        let snapshot = runner.activity_snapshot(&settings, now);
        assert_eq!(snapshot.state, crate::activity::ActivityState::Unknown);
        assert_eq!(
            activity_idle_check_delay(&settings, snapshot.idle_for),
            Some(configured_check_interval(&settings))
        );
    }
}

#[cfg(test)]
mod resource_thresholds_action_tests {
    use super::*;
    use crate::{
        control::process_restart::{RestartOutcome, RestartResult},
        foreground::ProcessActionTarget,
    };

    #[test]
    fn skipped_termination_reports_only_a_successful_restart_of_the_same_instances() {
        let target = |id| ProcessActionTarget {
            id,
            name: "app.exe".into(),
            executable_path: r"C:\Apps\app.exe".into(),
            creation_time: u64::from(id),
            session_id: Some(1),
            is_service_account: Some(false),
        };
        let targets = [target(1), target(2)];
        let now = Instant::now();
        for result in [
            Ok(RestartOutcome::Relaunched),
            Err("Replacement could not start.".to_owned()),
        ] {
            let mut cycle = ResourceThresholdsActionCycle::default();
            assert_eq!(cycle.skipped_termination_reason(&targets), None);
            let expected = if result.is_ok() {
                "resource_thresholds.already_restarted"
            } else {
                "resource_thresholds.termination_already_handled"
            };
            let _ = cycle.restart_once(
                &targets,
                &mut Vec::new(),
                now,
                || Ok(false),
                || RestartResult {
                    termination_handled: vec![(1, 1), (2, 2)],
                    result,
                },
            );
            assert_eq!(cycle.skipped_termination_reason(&targets), Some(expected));
            assert_eq!(
                cycle.skipped_termination_reason(&[target(2), target(1)]),
                Some(expected)
            );
            let mut replacement = target(1);
            replacement.creation_time += 1;
            assert_eq!(cycle.skipped_termination_reason(&[replacement]), None);
        }
        let mut cycle = ResourceThresholdsActionCycle::default();
        let _ = cycle.restart_once(
            &[target(3)],
            &mut Vec::new(),
            now,
            || Ok(false),
            || RestartResult {
                termination_handled: vec![(3, 3)],
                result: Ok(RestartOutcome::Relaunched),
            },
        );
        cycle.termination_handled.insert((1, 1));
        assert_eq!(cycle.skipped_termination_reason(&targets), None);
        cycle.termination_handled.insert((2, 2));
        assert_eq!(
            cycle.skipped_termination_reason(&targets),
            Some("resource_thresholds.termination_already_handled")
        );
        assert_eq!(cycle.skipped_termination_reason(&[]), None);
    }

    #[test]
    fn restarts_share_an_attempt_across_monitors_and_cool_down_across_replacements() {
        for result in [
            Ok(RestartOutcome::Relaunched),
            Err("Stopped one process; another was denied.".to_owned()),
        ] {
            let mut cycle = ResourceThresholdsActionCycle::default();
            let target = |id| ProcessActionTarget {
                id,
                name: "app.exe".into(),
                executable_path: r"C:\Apps\app.exe".into(),
                creation_time: u64::from(id),
                session_id: Some(1),
                is_service_account: Some(false),
            };
            let targets = [target(1), target(2)];
            let start = Instant::now();
            let mut cooldowns = Vec::new();
            let mut launches = 0;
            for (batch, success) in [
                (targets.to_vec(), ResourceThresholdsRestartOutcome::Applied),
                (
                    targets.into_iter().rev().collect(),
                    ResourceThresholdsRestartOutcome::AlreadyRestarted,
                ),
            ] {
                assert_eq!(
                    cycle.restart_once(
                        &batch,
                        &mut cooldowns,
                        start,
                        || Ok(false),
                        || {
                            launches += 1;
                            RestartResult {
                                termination_handled: vec![(1, 1)],
                                result: result.clone(),
                            }
                        },
                    ),
                    result.clone().map(|_| success)
                );
            }
            assert_eq!(launches, 1);
            assert_eq!(cycle.termination_handled, BTreeSet::from([(1, 1)]));
            let mut replacement = target(3);
            replacement.executable_path = "c:/apps/APP.exe".into();
            let mut next_cycle = ResourceThresholdsActionCycle::default();
            let just_before_expiry =
                start + RESOURCE_THRESHOLDS_RESTART_COOLDOWN - Duration::from_millis(1);
            assert_eq!(
                next_cycle.restart_once(
                    std::slice::from_ref(&replacement),
                    &mut cooldowns,
                    just_before_expiry,
                    || panic!("Cooldown must not query App Suspension"),
                    || panic!("Cooldown must not attempt a restart"),
                ),
                Ok(ResourceThresholdsRestartOutcome::CoolingDown)
            );
            assert_eq!(
                next_cycle.skipped_termination_reason(std::slice::from_ref(&replacement)),
                None
            );

            let mut independent = target(4);
            independent.executable_path = r"C:\Other\app.exe".into();
            assert_eq!(
                next_cycle.restart_once(
                    &[independent],
                    &mut cooldowns,
                    just_before_expiry,
                    || Ok(false),
                    || RestartResult {
                        termination_handled: Vec::new(),
                        result: Ok(RestartOutcome::Relaunched),
                    },
                ),
                Ok(ResourceThresholdsRestartOutcome::Applied)
            );
            assert_eq!(
                ResourceThresholdsActionCycle::default().restart_once(
                    &[replacement],
                    &mut cooldowns,
                    start + RESOURCE_THRESHOLDS_RESTART_COOLDOWN,
                    || Ok(false),
                    || RestartResult {
                        termination_handled: vec![(3, 3)],
                        result: Ok(RestartOutcome::Relaunched)
                    },
                ),
                Ok(ResourceThresholdsRestartOutcome::Applied)
            );
        }
    }

    #[test]
    fn blocked_or_cancelled_restarts_leave_cooldown_and_termination_untouched() {
        let targets = [ProcessActionTarget {
            id: 1,
            name: "app.exe".into(),
            executable_path: r"C:\Apps\app.exe".into(),
            creation_time: 1,
            session_id: Some(1),
            is_service_account: Some(false),
        }];
        let now = Instant::now();
        let mut cooldowns = Vec::new();
        for (blocked, expected) in [
            (
                Ok(true),
                Ok(ResourceThresholdsRestartOutcome::BlockedByAppSuspension),
            ),
            (
                Err("Job membership unavailable".to_owned()),
                Err("Job membership unavailable".to_owned()),
            ),
        ] {
            let mut cycle = ResourceThresholdsActionCycle::default();
            let outcome = cycle.restart_once(
                &targets,
                &mut cooldowns,
                now,
                || blocked,
                || panic!("Blocked restart must not pause Keep Running or stop the app"),
            );
            assert_eq!(outcome, expected);
            assert!(cooldowns.is_empty());
            assert_eq!(cycle.skipped_termination_reason(&targets), None);
        }
        let mut cycle = ResourceThresholdsActionCycle::default();
        assert_eq!(
            cycle.restart_once(
                &targets,
                &mut cooldowns,
                now,
                || Ok(false),
                || RestartResult {
                    termination_handled: Vec::new(),
                    result: Ok(RestartOutcome::Cancelled),
                }
            ),
            Ok(ResourceThresholdsRestartOutcome::Cancelled)
        );
        assert!(cooldowns.is_empty());
        assert_eq!(cycle.skipped_termination_reason(&targets), None);
    }
}
