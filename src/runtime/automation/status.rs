use super::*;
use crate::config::normalize_path_slashes;

pub(super) struct AutomationSnapshot {
    pub(super) settings: Arc<Settings>,
    pub(super) change_generation: u64,
    pub(super) process_control_commands: VecDeque<ProcessControlCommand>,
    pub(super) action_log_clear_requested: bool,
    pub(super) input_activity: InputActivityTracker,
    pub(super) wake_events: AutomationWakeEvents,
    pub(super) guarded_thresholds: BTreeSet<&'static str>,
    pub(super) keep_running_resets: keep_running::PendingResets,
    pub(super) instance_limits_resets: instance_limits::PendingResets,
    pub(super) instance_limits_preview:
        Option<Arc<crate::process_values::instance_limits::Preview>>,
    pub(super) instance_balancing_resets: instance_balancing::PendingResets,
    pub(super) sleep_prevention_settings: PendingSleepPreventionSettings,
    pub(super) windows_event_watcher_active: bool,
}

pub(super) fn automation_snapshot(shared: &SharedAutomationState) -> Option<AutomationSnapshot> {
    let mut state = shared.lock_state();
    (!state.stop_requested).then(|| AutomationSnapshot {
        settings: state.settings.clone(),
        input_activity: state.input_activity,
        change_generation: state.change_generation,
        process_control_commands: std::mem::take(&mut state.process_control_commands),
        action_log_clear_requested: std::mem::take(&mut state.action_log_clear_requested),
        wake_events: std::mem::take(&mut state.pending_events),
        guarded_thresholds: std::mem::take(&mut state.pending_guarded_thresholds),
        keep_running_resets: std::mem::take(&mut state.pending_keep_running_resets),
        instance_limits_resets: std::mem::take(&mut state.pending_instance_limits_resets),
        instance_limits_preview: state
            .status
            .instance_limits
            .as_ref()
            .and_then(|view| view.preview.clone()),
        instance_balancing_resets: std::mem::take(&mut state.pending_instance_balancing_resets),
        sleep_prevention_settings: std::mem::take(&mut state.pending_sleep_prevention_settings),
        windows_event_watcher_active: state.windows_event_watcher_active,
    })
}

pub(super) fn set_windows_event_watcher_active(shared: &SharedAutomationState, active: bool) {
    let mut state = shared.lock_state();
    if state.windows_event_watcher_active == active {
        return;
    }

    state.windows_event_watcher_active = active;
    instance_limits::invalidate_view(shared, &mut state);
    let change = &mut state.pending_events.windows_event_watcher_change;
    if active {
        change.get_or_insert(WindowsEventWatcherChange::Started);
    } else {
        *change = Some(WindowsEventWatcherChange::Lost);
    }
    if instance_balancing::clear_rule_status(&mut state) {
        bump_status_generation(shared, &mut state);
    }
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn notify_windows_event_watcher_lost(
    shared: &SharedAutomationState,
    mode: WindowsEventWatcherMode,
) {
    if !matches!(
        mode,
        WindowsEventWatcherMode::SuspendResumeOnly
            | WindowsEventWatcherMode::SuspendResumeWithOptionalSession
    ) {
        set_windows_event_watcher_active(shared, false);
        return;
    }
    let mut state = shared.lock_state();
    if state.stop_requested
        || state.pending_events.resource_thresholds_watcher_gap
        || !feature_refresh_required(
            &state.settings,
            resource_thresholds_required(&state.settings),
        )
    {
        return;
    }
    state.pending_events.resource_thresholds_watcher_gap = true;
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn notify_tray_visibility_changed(shared: &SharedAutomationState, hidden: bool) {
    let mut state = shared.lock_state();
    // Serialize publication with close_intake even when automation is idle or failed.
    // Only update the mailbox here. The self-power owner performs the native work.
    if let Some(request) = &state.tray_power {
        request.set_hidden_mode(hidden);
    }
    if hidden && state.status.instance_limits.take().is_some() {
        bump_status_generation(shared, &mut state);
    }
    if state.stop_requested || !state.worker_accepting_work {
        return;
    }
    state.pending_events.tray_visibility_changed = true;
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn notify_temporary_sleep_watcher(shared: &SharedAutomationState, interrupted: bool) {
    let mut state = shared.lock_state();
    if state.stop_requested || !state.worker_accepting_work {
        return;
    }
    if interrupted {
        state
            .pending_events
            .temporary_sleep_prevention_interrupted_at = Some(Instant::now());
    }
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn notify_windows_event(shared: &SharedAutomationState, event: WindowsAutomationEvent) {
    let mut state = shared.lock_state();
    if state.stop_requested
        || (event == WindowsAutomationEvent::SessionNotificationsRestored
            && state.pending_events.resource_thresholds_watcher_gap)
    {
        return;
    }
    if !windows_event_wake_required(&state.settings, event) {
        // A focus change can invalidate an in-flight preview without scheduling a pass.
        if event == WindowsAutomationEvent::ForegroundChanged
            && state
                .status
                .instance_limits
                .as_ref()
                .is_some_and(|view| view.preview.is_some())
        {
            state.pending_events.instance_preview_focus_changed = true;
        }
        return;
    }

    if event == WindowsAutomationEvent::AppearanceChanged {
        state.status.appearance_change_generation =
            state.status.appearance_change_generation.wrapping_add(1);
        bump_status_generation(shared, &mut state);
        return;
    }
    let instance_context_changed = matches!(
        event,
        WindowsAutomationEvent::SessionChanged | WindowsAutomationEvent::SuspendResume
    );
    if instance_context_changed {
        instance_limits::invalidate_view(shared, &mut state);
    }
    let placement_context_changed = instance_context_changed
        || (event == WindowsAutomationEvent::PowerChanged
            && cpu_allocation_source_difference(&state.settings).is_some());
    if placement_context_changed && instance_balancing::clear_rule_status(&mut state) {
        bump_status_generation(shared, &mut state);
    }
    state.pending_events.insert_windows_event(event);
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn notify_input_event(
    shared: &SharedAutomationState,
    source: &Arc<AtomicBool>,
    events: InputHookEvents,
) {
    let mut state = shared.lock_state();
    if state.stop_requested
        || !state
            .input_hook_source
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, source))
    {
        return;
    }
    state.input_activity.record(events, Instant::now());
    let input_activity = input_hook_should_check_activity(&state.settings, events);
    let app_switch = input_hook_should_check_app_switch(&state.settings, events);
    let app_switch_mouse_click =
        input_hook_should_check_app_switch_mouse_click(&state.settings, events);
    if !(input_activity || app_switch || app_switch_mouse_click) {
        return;
    }

    state.pending_events.input_activity |= input_activity;
    state.pending_events.app_switch |= app_switch;
    state.pending_events.app_switch_mouse_click |= app_switch_mouse_click;
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}

pub(super) fn update_efficiency_mode_status(
    shared: &SharedAutomationState,
    status: EfficiencyModeSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.efficiency_mode,
        |feature_status| &mut feature_status.efficiency_mode,
    );
}

pub(super) fn update_app_suspension_status(
    shared: &SharedAutomationState,
    status: AppSuspensionSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.app_suspension),
        |feature_status| &feature_status.app_suspension,
        |feature_status| &mut feature_status.app_suspension,
    );
}

pub(super) fn update_keep_running_status(
    shared: &SharedAutomationState,
    status: KeepRunningSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.keep_running,
        |feature_status| &mut feature_status.keep_running,
    );
}

pub(super) fn update_cpu_sets_soft_status(
    shared: &SharedAutomationState,
    status: CpuAllocationSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.cpu_sets_soft),
        |feature_status| &feature_status.cpu_sets_soft,
        |feature_status| &mut feature_status.cpu_sets_soft,
    );
}

pub(super) fn update_processor_affinity_hard_status(
    shared: &SharedAutomationState,
    status: CpuAllocationSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.processor_affinity_hard)
        },
        |feature_status| &feature_status.processor_affinity_hard,
        |feature_status| &mut feature_status.processor_affinity_hard,
    );
}

fn append_unique_executable_paths(executable_paths: &[String], target: &mut Vec<String>) -> bool {
    let old_len = target.len();
    for executable_path in executable_paths {
        let executable_path = normalize_path_slashes(executable_path);
        let path = Path::new(executable_path.as_ref());
        if path.is_absolute()
            && !target
                .iter()
                .any(|existing| same_executable_path(Path::new(existing), path))
        {
            target.push(executable_path.into_owned());
        }
    }
    target.len() != old_len
}

pub(super) fn merge_auto_exclusion_patch(
    target: &mut AutoExclusionPatch,
    incoming: AutoExclusionPatch,
) -> bool {
    let mut changed = false;
    changed |= append_unique_executable_paths(&incoming.app_suspension, &mut target.app_suspension);
    changed |= append_unique_executable_paths(&incoming.cpu_sets_soft, &mut target.cpu_sets_soft);
    changed |= append_unique_executable_paths(
        &incoming.processor_affinity_hard,
        &mut target.processor_affinity_hard,
    );
    changed |= append_unique_executable_paths(&incoming.cpu_limiter, &mut target.cpu_limiter);
    changed |= append_unique_executable_paths(
        &incoming.adaptive_engine_process,
        &mut target.adaptive_engine_process,
    );
    changed |= append_unique_executable_paths(&incoming.io_priority, &mut target.io_priority);
    changed |=
        append_unique_executable_paths(&incoming.process_priority, &mut target.process_priority);
    changed |=
        append_unique_executable_paths(&incoming.thread_priority, &mut target.thread_priority);
    changed |= append_unique_executable_paths(
        &incoming.dynamic_priority_boost,
        &mut target.dynamic_priority_boost,
    );
    changed |= append_unique_executable_paths(&incoming.gpu_priority, &mut target.gpu_priority);
    changed |=
        append_unique_executable_paths(&incoming.memory_priority, &mut target.memory_priority);
    changed |= append_unique_executable_paths(&incoming.memory_trim, &mut target.memory_trim);
    changed
}

pub(super) fn update_cpu_limiter_status(
    shared: &SharedAutomationState,
    status: CpuLimiterSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.cpu_limiter),
        |feature_status| &feature_status.cpu_limiter,
        |feature_status| &mut feature_status.cpu_limiter,
    );
}

pub(super) fn update_by_running_app_status(
    shared: &SharedAutomationState,
    status: ByRunningAppSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.by_running_app,
        |feature_status| &mut feature_status.by_running_app,
    );
}

pub(super) fn update_adaptive_engine_process_status(
    shared: &SharedAutomationState,
    status: AdaptiveEngineProcessSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.adaptive_engine_process)
        },
        |feature_status| &feature_status.adaptive_engine_process,
        |feature_status| &mut feature_status.adaptive_engine_process,
    );
}

pub(super) fn update_bottleneck_classifier_status(
    shared: &SharedAutomationState,
    status: BottleneckSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.bottleneck_classifier,
        |feature_status| &mut feature_status.bottleneck_classifier,
    );
}

pub(super) fn update_io_priority_status(
    shared: &SharedAutomationState,
    status: IoPrioritySnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.io_priority),
        |feature_status| &feature_status.io_priority,
        |feature_status| &mut feature_status.io_priority,
    );
}

pub(super) fn update_process_priority_status(
    shared: &SharedAutomationState,
    status: ProcessPrioritySnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.process_priority)
        },
        |feature_status| &feature_status.process_priority,
        |feature_status| &mut feature_status.process_priority,
    );
}

pub(super) fn update_thread_priority_status(
    shared: &SharedAutomationState,
    status: ThreadPrioritySnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.thread_priority)
        },
        |feature_status| &feature_status.thread_priority,
        |feature_status| &mut feature_status.thread_priority,
    );
}

pub(super) fn update_dynamic_priority_boost_status(
    shared: &SharedAutomationState,
    status: DynamicPriorityBoostSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.dynamic_priority_boost)
        },
        |feature_status| &feature_status.dynamic_priority_boost,
        |feature_status| &mut feature_status.dynamic_priority_boost,
    );
}

pub(super) fn update_gpu_priority_status(
    shared: &SharedAutomationState,
    status: GpuPrioritySnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.gpu_priority),
        |feature_status| &feature_status.gpu_priority,
        |feature_status| &mut feature_status.gpu_priority,
    );
}

pub(super) fn update_memory_priority_status(
    shared: &SharedAutomationState,
    status: MemoryPrioritySnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| {
            append_unique_executable_paths(path_list, &mut pending.memory_priority)
        },
        |feature_status| &feature_status.memory_priority,
        |feature_status| &mut feature_status.memory_priority,
    );
}

pub(super) fn update_memory_trim_status(
    shared: &SharedAutomationState,
    status: MemoryTrimSnapshot,
) {
    update_status_with_auto_exclusions(
        shared,
        status,
        |status| &status.auto_excluded_processes,
        |pending, path_list| append_unique_executable_paths(path_list, &mut pending.memory_trim),
        |feature_status| &feature_status.memory_trim,
        |feature_status| &mut feature_status.memory_trim,
    );
}

pub(super) fn update_timer_resolution_status(
    shared: &SharedAutomationState,
    status: TimerResolutionSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.timer_resolution,
        |feature_status| &mut feature_status.timer_resolution,
    );
}

pub(super) fn update_sleep_prevention_status(
    shared: &SharedAutomationState,
    status: SleepPreventionSnapshot,
) {
    update_feature_status(
        shared,
        status,
        |feature_status| &feature_status.sleep_prevention,
        |feature_status| &mut feature_status.sleep_prevention,
    );
}

pub(super) fn update_worker_error(shared: &SharedAutomationState, error: Option<String>) {
    let mut state = shared.lock_state();
    if state.status.worker_error != error {
        if let Some(error) = &error {
            (shared.diagnostics.error)("runtime.automation.worker_failed", format_args!("{error}"));
        }
        state.status.worker_error = error;
        bump_status_generation(shared, &mut state);
    }
}

pub(super) fn update_power_plan_status(
    shared: &SharedAutomationState,
    status: PowerPlanStatus,
    rule_context: Option<&PowerPlanRuleContext>,
) {
    let mut state = shared.lock_state();
    let plan_changed = state.status.power_plan_status.as_ref() != &status;
    let context_changed = state.status.power_plan_rule_context.as_ref() != rule_context;
    if !plan_changed && !context_changed {
        return;
    }
    if plan_changed {
        state.status.power_plan_status = Arc::new(status);
    }
    if context_changed {
        state.status.power_plan_rule_context = rule_context.cloned();
    }
    bump_status_generation(shared, &mut state);
}

pub(super) fn update_feature_status<T: PartialEq>(
    shared: &SharedAutomationState,
    status: T,
    current: impl for<'a> FnOnce(&'a RuntimeFeatureStatus) -> &'a T,
    field: impl for<'a> FnOnce(&'a mut RuntimeFeatureStatus) -> &'a mut T,
) {
    let mut state = shared.lock_state();
    if current(state.status.feature_status.as_ref()) == &status {
        return;
    }
    *field(Arc::make_mut(&mut state.status.feature_status)) = status;
    bump_status_generation(shared, &mut state);
}

pub(super) fn update_status_with_auto_exclusions<T: PartialEq>(
    shared: &SharedAutomationState,
    status: T,
    auto_excluded_processes: impl for<'a> FnOnce(&'a T) -> &'a [String],
    pending_update: impl for<'a> FnOnce(&'a mut AutoExclusionPatch, &[String]) -> bool,
    current_status: impl for<'a> FnOnce(&'a RuntimeFeatureStatus) -> &'a T,
    status_field: impl for<'a> FnOnce(&'a mut RuntimeFeatureStatus) -> &'a mut T,
) {
    let mut state = shared.lock_state();
    let pending_changed = !state.stop_requested
        && pending_update(
            &mut state.pending_auto_exclusions,
            auto_excluded_processes(&status),
        );
    if pending_changed {
        let persisted_revision = state.persisted_revision;
        let base_revision = *state
            .pending_auto_exclusions_revision
            .get_or_insert(persisted_revision);
        state.pending_auto_exclusions.base_revision = base_revision;
        shared
            .pending_auto_exclusions_generation
            .fetch_add(1, Ordering::Release);
    }

    if current_status(state.status.feature_status.as_ref()) != &status {
        *status_field(Arc::make_mut(&mut state.status.feature_status)) = status;
        bump_status_generation(shared, &mut state);
    }
    // Coalesce newly suppressed paths into an outstanding save retry.
    let notify = pending_changed && state.exclusion_retry == ExclusionRetry::Ready;
    drop(state);
    if notify {
        wake_auto_exclusions(shared);
    }
}

pub(super) fn wake_auto_exclusions(shared: &SharedAutomationState) {
    let wake = lock_unpoisoned(&shared.auto_exclusion_wake).clone();
    if let Some(wake) = wake {
        wake();
    }
}

pub(super) fn update_action_log(
    shared: &SharedAutomationState,
    state: &mut AutomationWorkerState,
    entries: Arc<[ActionLogEntry]>,
    summaries: ActionLogSummaries,
) {
    if state.action_log_clear_requested {
        return;
    }
    let summaries = Arc::new(summaries);
    if state.status.action_log_entries == entries && state.status.action_log_summaries == summaries
    {
        return;
    }
    state.status.action_log_entries = entries;
    state.status.action_log_summaries = summaries;
    bump_status_generation(shared, state);
}

pub(super) fn bump_status_generation(
    shared: &SharedAutomationState,
    state: &mut AutomationWorkerState,
) {
    state.status.generation = state.status.generation.wrapping_add(1);
    shared
        .status_generation
        .store(state.status.generation, Ordering::Release);
}

pub(super) fn configure_input_activity(
    shared: &SharedAutomationState,
    source: Option<(Arc<AtomicBool>, InputHookConfig)>,
) {
    let mut state = shared.lock_state();
    // The same state lock orders readiness publication and worker exit for this generation.
    if source
        .as_ref()
        .is_some_and(|(stopped, _)| stopped.load(Ordering::Relaxed))
    {
        return;
    }
    set_input_activity(shared, &mut state, source);
}

pub(super) fn input_hook_stopped(shared: &SharedAutomationState, source: &Arc<AtomicBool>) {
    let mut state = shared.lock_state();
    source.store(true, Ordering::Relaxed);
    if state
        .input_hook_source
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, source))
    {
        set_input_activity(shared, &mut state, None);
    }
}

fn set_input_activity(
    shared: &SharedAutomationState,
    state: &mut AutomationWorkerState,
    source: Option<(Arc<AtomicBool>, InputHookConfig)>,
) {
    let (source, config) = source.map_or_else(
        || (None, InputHookConfig::default()),
        |(source, config)| (Some(source), config),
    );
    state.input_hook_source = source;
    state.input_activity.configure(config, Instant::now());
    state.pending_events.input_activity = true;
    state.pending_events.app_switch = false;
    state.pending_events.app_switch_mouse_click = false;
    state.change_generation = state.change_generation.wrapping_add(1);
    shared.changed.notify_one();
}
